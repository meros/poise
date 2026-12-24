//! Skips GL calls that would set a value already in place (step 7b part 2, item A in
//! docs/history/efficiency.md). At 40 windows a frame makes 150 to 300 draws, each with its program
//! and a dozen uniforms. Most of those uniforms hold the value they held at the last draw with that
//! program (the output size, the colour transform, the texture unit). The driver checks and
//! validates every call anyway: about 16 % of a GLES open on iris.
//!
//! What is cached, and why it stays true:
//! - **Uniform values**, per (program, location). A uniform belongs to its program object, and
//!   only Poise's own code sets uniforms on Poise's programs. Smithay, captures and imports use
//!   their own programs, so they cannot change these values. A program id can come back only after
//!   the program is deleted. Every `DeleteProgram` through [`CachedGl`] forgets all cached values,
//!   and so does a new pipeline (context loss: `GlesRenderBackend` makes a new cache with it).
//! - **The current program**, within one [`CachedGl`] only. A `CachedGl` is made for each entry
//!   into Poise's GL code (a frame, a capture, a trim) and starts with the program unknown. Code
//!   outside Poise (Smithay's renderer, EGL image imports, the cursor) runs only between those
//!   entries, never inside one.
//!
//! A debug build checks the cache against `glGet` at the end of each frame
//! ([`CachedGl::verify`]), so every GLES test also tests the cache. `tests/gl_state_cache.rs`
//! compares the pixels of cached and uncached frames.

#![allow(non_snake_case)] // The shadowing methods keep the GL names, so call sites stay as they are.

use std::cell::{Cell, RefCell};
use std::ops::Deref;

use smithay::backend::renderer::gles::ffi;
use smithay::backend::renderer::gles::ffi::types::{GLboolean, GLfloat, GLint, GLsizei, GLuint};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
enum Kind {
    /// Not set through the cache: never matches.
    #[default]
    Unset,
    Int,
    Float(u8),
    Mat3,
    Mat4,
}

impl Kind {
    #[cfg(debug_assertions)]
    fn words(self) -> usize {
        match self {
            Self::Unset => 0,
            Self::Int => 1,
            Self::Float(n) => usize::from(n),
            Self::Mat3 => 9,
            Self::Mat4 => 16,
        }
    }
}

/// What one uniform location was set to: its words as GL got them, `[u32; 4]` for scalars and
/// vectors, `[u32; 16]` for matrices (a 3x3 one padded with zeros). Fixed-size arrays compare
/// without a call to `memcmp`.
#[derive(Clone, Copy, Default)]
struct Slot {
    kind: Kind,
    small: [u32; 4],
    big: [u32; 16],
}

/// Program and location ids past these are not cached (GL hands out small ones).
const MAX_PROGRAM: usize = 4096;
const MAX_LOCATION: usize = 1024;

/// Slots by program id, then by location: a frame looks up a dozen uniforms per draw, so this is
/// two indexings, not a hash.
#[derive(Default)]
struct Values {
    programs: Vec<Vec<Slot>>,
}

impl Values {
    fn clear(&mut self) {
        self.programs.clear();
    }

    fn slot(&mut self, program: GLuint, location: GLint) -> Option<&mut Slot> {
        let (p, l) = (program as usize, usize::try_from(location).ok()?);
        if p >= MAX_PROGRAM || l >= MAX_LOCATION {
            return None;
        }
        if self.programs.len() <= p {
            self.programs.resize_with(p + 1, Vec::new);
        }
        let slots = &mut self.programs[p];
        if slots.len() <= l {
            slots.resize(l + 1, Slot::default());
        }
        Some(&mut slots[l])
    }

    #[cfg(debug_assertions)]
    fn iter(&self) -> impl Iterator<Item = (GLuint, GLint, &Slot)> {
        self.programs.iter().enumerate().flat_map(|(p, slots)| {
            slots
                .iter()
                .enumerate()
                .filter(|(_, s)| s.kind != Kind::Unset)
                .map(move |(l, s)| (p as GLuint, l as GLint, s))
        })
    }
}

/// The GL state Poise's renderer set last, shared by the [`CachedGl`]s of one GL context.
#[derive(Default)]
pub(super) struct GlStateCache {
    disabled: Cell<bool>,
    program: Cell<Option<GLuint>>,
    values: RefCell<Values>,
    skipped: Cell<u64>,
}

impl GlStateCache {
    /// Turns the cache off (every call goes to GL) or on again; for pixel tests against an
    /// uncached run.
    pub(super) fn set_enabled(&self, on: bool) {
        self.disabled.set(!on);
        self.program.set(None);
        self.values.borrow_mut().clear();
    }

    /// Forgets every cached value, for a new set of programs.
    pub(super) fn forget_all(&self) {
        self.program.set(None);
        self.values.borrow_mut().clear();
    }

    /// GL calls skipped since the cache was made.
    pub(super) fn skipped(&self) -> u64 {
        self.skipped.get()
    }
}

/// `ffi::Gles2` with the calls of [`GlStateCache`] going through the cache. Everything else
/// derefs to the plain GL functions.
pub(super) struct CachedGl<'a> {
    gl: &'a ffi::Gles2,
    cache: &'a GlStateCache,
}

impl Deref for CachedGl<'_> {
    type Target = ffi::Gles2;

    fn deref(&self) -> &ffi::Gles2 {
        self.gl
    }
}

impl<'a> CachedGl<'a> {
    /// An entry into Poise's GL code: the current program is unknown until it is set.
    pub(super) fn new(gl: &'a ffi::Gles2, cache: &'a GlStateCache) -> Self {
        cache.program.set(None);
        Self { gl, cache }
    }

    pub(super) unsafe fn UseProgram(&self, program: GLuint) {
        if !self.cache.disabled.get() && self.cache.program.get() == Some(program) {
            self.cache.skipped.set(self.cache.skipped.get() + 1);
            return;
        }
        unsafe { self.gl.UseProgram(program) };
        self.cache.program.set(Some(program));
    }

    pub(super) unsafe fn DeleteProgram(&self, program: GLuint) {
        self.cache.values.borrow_mut().clear();
        if self.cache.program.get() == Some(program) {
            self.cache.program.set(None);
        }
        unsafe { self.gl.DeleteProgram(program) };
    }

    /// Whether `location` of the current program must be set to `small` (a scalar or vector of
    /// `kind`, unused words zero); records it if so.
    fn changes(&self, location: GLint, kind: Kind, small: [u32; 4]) -> bool {
        if location < 0 {
            return false;
        }
        let Some(program) = self.cache.program.get() else {
            return true;
        };
        if self.cache.disabled.get() {
            return true;
        }
        let mut values = self.cache.values.borrow_mut();
        let Some(slot) = values.slot(program, location) else {
            return true;
        };
        if slot.kind == kind && slot.small == small {
            self.cache.skipped.set(self.cache.skipped.get() + 1);
            return false;
        }
        slot.kind = kind;
        slot.small = small;
        true
    }

    /// As [`Self::changes`], for a matrix.
    fn changes_matrix(&self, location: GLint, kind: Kind, big: &[u32; 16]) -> bool {
        if location < 0 {
            return false;
        }
        let Some(program) = self.cache.program.get() else {
            return true;
        };
        if self.cache.disabled.get() {
            return true;
        }
        let mut values = self.cache.values.borrow_mut();
        let Some(slot) = values.slot(program, location) else {
            return true;
        };
        if slot.kind == kind && slot.big == *big {
            self.cache.skipped.set(self.cache.skipped.get() + 1);
            return false;
        }
        slot.kind = kind;
        slot.big = *big;
        true
    }

    /// Forgets `count` locations from `location` of the current program: set by an array call.
    fn forget(&self, location: GLint, count: GLsizei) {
        if let Some(program) = self.cache.program.get() {
            let mut values = self.cache.values.borrow_mut();
            for l in location..location.saturating_add(count) {
                if let Some(slot) = values.slot(program, l) {
                    slot.kind = Kind::Unset;
                }
            }
        }
    }

    pub(super) unsafe fn Uniform1i(&self, location: GLint, v0: GLint) {
        if self.changes(location, Kind::Int, [v0 as u32, 0, 0, 0]) {
            unsafe { self.gl.Uniform1i(location, v0) };
        }
    }

    pub(super) unsafe fn Uniform1f(&self, location: GLint, v0: GLfloat) {
        if self.changes(location, Kind::Float(1), [v0.to_bits(), 0, 0, 0]) {
            unsafe { self.gl.Uniform1f(location, v0) };
        }
    }

    pub(super) unsafe fn Uniform2f(&self, location: GLint, v0: GLfloat, v1: GLfloat) {
        if self.changes(location, Kind::Float(2), [v0.to_bits(), v1.to_bits(), 0, 0]) {
            unsafe { self.gl.Uniform2f(location, v0, v1) };
        }
    }

    pub(super) unsafe fn Uniform3f(&self, location: GLint, v0: GLfloat, v1: GLfloat, v2: GLfloat) {
        let words = [v0.to_bits(), v1.to_bits(), v2.to_bits(), 0];
        if self.changes(location, Kind::Float(3), words) {
            unsafe { self.gl.Uniform3f(location, v0, v1, v2) };
        }
    }

    pub(super) unsafe fn Uniform4f(
        &self,
        location: GLint,
        v0: GLfloat,
        v1: GLfloat,
        v2: GLfloat,
        v3: GLfloat,
    ) {
        let words = [v0.to_bits(), v1.to_bits(), v2.to_bits(), v3.to_bits()];
        if self.changes(location, Kind::Float(4), words) {
            unsafe { self.gl.Uniform4f(location, v0, v1, v2, v3) };
        }
    }

    pub(super) unsafe fn Uniform1fv(&self, location: GLint, count: GLsizei, value: *const GLfloat) {
        self.forget(location, count);
        unsafe { self.gl.Uniform1fv(location, count, value) };
    }

    pub(super) unsafe fn Uniform4fv(&self, location: GLint, count: GLsizei, value: *const GLfloat) {
        self.forget(location, count);
        unsafe { self.gl.Uniform4fv(location, count, value) };
    }

    pub(super) unsafe fn UniformMatrix3fv(
        &self,
        location: GLint,
        count: GLsizei,
        transpose: GLboolean,
        value: *const GLfloat,
    ) {
        if count == 1 && transpose == ffi::FALSE && !value.is_null() {
            let m = unsafe { std::slice::from_raw_parts(value, 9) };
            let words: [u32; 16] = std::array::from_fn(|i| m.get(i).map_or(0, |v| v.to_bits()));
            if !self.changes_matrix(location, Kind::Mat3, &words) {
                return;
            }
        } else {
            self.forget(location, count);
        }
        unsafe { self.gl.UniformMatrix3fv(location, count, transpose, value) };
    }

    pub(super) unsafe fn UniformMatrix4fv(
        &self,
        location: GLint,
        count: GLsizei,
        transpose: GLboolean,
        value: *const GLfloat,
    ) {
        if count == 1 && transpose == ffi::FALSE && !value.is_null() {
            let m = unsafe { std::slice::from_raw_parts(value, 16) };
            let words: [u32; 16] = std::array::from_fn(|i| m[i].to_bits());
            if !self.changes_matrix(location, Kind::Mat4, &words) {
                return;
            }
        } else {
            self.forget(location, count);
        }
        unsafe { self.gl.UniformMatrix4fv(location, count, transpose, value) };
    }

    /// Debug builds: the cache must agree with GL. Panics on the first value that differs.
    #[cfg(debug_assertions)]
    pub(super) unsafe fn verify(&self) {
        if self.cache.disabled.get() {
            return;
        }
        let gl = self.gl;
        if let Some(program) = self.cache.program.get() {
            let mut current = 0;
            unsafe { gl.GetIntegerv(ffi::CURRENT_PROGRAM, &raw mut current) };
            assert_eq!(
                current as GLuint, program,
                "GL state cache: the current program changed behind it"
            );
        }
        for (program, location, slot) in self.cache.values.borrow().iter() {
            let kind = slot.kind;
            let words: Vec<u32> = match kind {
                Kind::Mat3 | Kind::Mat4 => slot.big.to_vec(),
                _ => slot.small.to_vec(),
            };
            if unsafe { gl.IsProgram(program) } != ffi::TRUE {
                panic!("GL state cache: program {program} was deleted behind it");
            }
            let n = kind.words();
            let got: Vec<u32> = if kind == Kind::Int {
                let mut v = [0 as GLint; 16];
                unsafe { gl.GetUniformiv(program, location, v.as_mut_ptr()) };
                v[..n].iter().map(|&x| x as u32).collect()
            } else {
                let mut v = [0 as GLfloat; 16];
                unsafe { gl.GetUniformfv(program, location, v.as_mut_ptr()) };
                v[..n].iter().map(|x| x.to_bits()).collect()
            };
            assert_eq!(
                got,
                words[..n],
                "GL state cache: program {program} location {location} ({kind:?}) differs from GL"
            );
        }
    }
}
