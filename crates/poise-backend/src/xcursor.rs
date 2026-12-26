//! Xcursor theme discovery, binary parser, cache, and crisp programmatic fallback cursors.
//!
//! Replaces the single hardcoded 20px triangle for `CursorImageStatus::Named(_)` with real
//! freedesktop Xcursor themes (`XCURSOR_THEME`, `XCURSOR_SIZE`, `XCURSOR_PATH`, `XDG_DATA_DIRS`,
//! `index.theme` `Inherits=`) and clean per-shape fallbacks when no theme is installed.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use smithay::input::pointer::CursorIcon;

const XCURSOR_MAGIC: &[u8; 4] = b"Xcur";
const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
const DEFAULT_CURSOR_SIZE: u32 = 24;

/// Decoded cursor image in premultiplied little-endian `ARGB8888` (`[B, G, R, A]` per pixel),
/// matching DRM KMS `Fourcc::Argb8888` directly.
#[derive(Debug, Clone)]
pub struct LoadedCursor {
    pub width: u32,
    pub height: u32,
    pub hotspot_x: i32,
    pub hotspot_y: i32,
    /// Little-endian ARGB8888 (`[B, G, R, A]` bytes), `width * height * 4` bytes.
    pub argb8888: Vec<u8>,
}

impl LoadedCursor {
    /// Convert premultiplied little-endian `ARGB8888` (`[B, G, R, A]`) to `RGBA8` (`[R, G, B, A]`)
    /// for GLES `Fourcc::Abgr8888` software-cursor upload.
    #[must_use]
    pub fn to_rgba8(&self) -> Vec<u8> {
        let mut rgba = Vec::with_capacity(self.argb8888.len());
        for px in self.argb8888.chunks_exact(4) {
            rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        rgba
    }
}

/// The theme of sway's `seat * xcursor_theme`: `(name, size)`.
static CONFIGURED_THEME: std::sync::RwLock<Option<(String, u32)>> = std::sync::RwLock::new(None);

/// Use this pointer theme in place of `XCURSOR_THEME` and `XCURSOR_SIZE`, for the cursor and for
/// the programs Poise starts from now on, as sway's `seat_configure_xcursor` does with `setenv`.
/// Outputs set up before keep the theme they loaded.
pub fn configure_theme(theme: Option<(String, u32)>) {
    *CONFIGURED_THEME
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = theme;
}

fn configured_theme() -> Option<(String, u32)> {
    CONFIGURED_THEME
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

/// Give a child the configured pointer theme, if there is one.
pub(crate) fn apply_child_env(cmd: &mut std::process::Command) {
    if let Some((name, size)) = configured_theme() {
        cmd.env("XCURSOR_THEME", name)
            .env("XCURSOR_SIZE", size.to_string());
    }
}

/// Cached Xcursor theme loader keyed by `(CursorIcon, nominal_size_px)`.
pub struct CursorThemeCache {
    theme_name: String,
    base_size: u32,
    search_dirs: Vec<PathBuf>,
    cache: HashMap<(CursorIcon, u32), LoadedCursor>,
}

impl Default for CursorThemeCache {
    fn default() -> Self {
        Self::from_env()
    }
}

impl CursorThemeCache {
    /// Build a cursor theme cache from the configured theme ([`configure_theme`]), else
    /// `XCURSOR_THEME` and `XCURSOR_SIZE`, and standard icon paths.
    #[must_use]
    pub fn from_env() -> Self {
        if let Some((theme_name, base_size)) = configured_theme() {
            return Self::with_paths(theme_name, base_size, default_icon_search_dirs());
        }
        let theme_name = std::env::var("XCURSOR_THEME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "default".to_string());
        let base_size = std::env::var("XCURSOR_SIZE")
            .ok()
            .and_then(|s| s.trim().parse::<u32>().ok())
            .filter(|&n| n > 0)
            .unwrap_or(DEFAULT_CURSOR_SIZE)
            .clamp(8, 256);
        Self {
            theme_name,
            base_size,
            search_dirs: default_icon_search_dirs(),
            cache: HashMap::new(),
        }
    }

    /// Construct with explicit theme name, base size, and search directories (for unit tests).
    #[must_use]
    pub fn with_paths(theme_name: String, base_size: u32, search_dirs: Vec<PathBuf>) -> Self {
        Self {
            theme_name,
            base_size: base_size.clamp(8, 256),
            search_dirs,
            cache: HashMap::new(),
        }
    }

    /// Nominal cursor size scaled for `output_scale` (clamped to `[16, max_dim]`).
    #[must_use]
    pub fn target_size_for_scale(&self, output_scale: f32, max_size: (u32, u32)) -> u32 {
        let scaled = (self.base_size as f32 * output_scale.clamp(0.5, 4.0)).round() as u32;
        let max_dim = max_size.0.min(max_size.1).max(16);
        scaled.clamp(16, max_dim)
    }

    /// Look up (or load and cache) a named cursor at `nominal_size`, falling back to a crisp
    /// programmatic cursor tailored to `icon` when no theme file is found.
    pub fn load(&mut self, icon: CursorIcon, nominal_size: u32) -> &LoadedCursor {
        let key = (icon, nominal_size.clamp(16, 256));
        if !self.cache.contains_key(&key) {
            let loaded = self
                .load_from_theme(icon, key.1)
                .unwrap_or_else(|| render_programmatic_cursor(icon, key.1));
            self.cache.insert(key, loaded);
        }
        &self.cache[&key]
    }

    fn load_from_theme(&self, icon: CursorIcon, nominal_size: u32) -> Option<LoadedCursor> {
        let aliases = cursor_name_aliases(icon);
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        queue.push_back(self.theme_name.clone());
        if self.theme_name != "default" {
            queue.push_back("default".to_string());
        }

        while let Some(theme) = queue.pop_front() {
            if !visited.insert(theme.clone()) {
                continue;
            }
            for base_dir in &self.search_dirs {
                let theme_dir = base_dir.join(&theme);
                let cursors_dir = theme_dir.join("cursors");
                if cursors_dir.is_dir() {
                    for alias in aliases {
                        let candidate = cursors_dir.join(alias);
                        if let Ok(bytes) = std::fs::read(&candidate)
                            && let Some(parsed) = parse_xcursor(&bytes, nominal_size)
                        {
                            return Some(parsed);
                        }
                    }
                }
                let index_path = theme_dir.join("index.theme");
                if let Ok(text) = std::fs::read_to_string(&index_path) {
                    for parent in parse_index_theme_inherits(&text) {
                        if !visited.contains(&parent) {
                            queue.push_back(parent);
                        }
                    }
                }
            }
        }
        None
    }
}

/// Standard freedesktop Xcursor / icon search path order.
fn default_icon_search_dirs() -> Vec<PathBuf> {
    if let Ok(raw) = std::env::var("XCURSOR_PATH")
        && !raw.trim().is_empty()
    {
        return raw
            .split(':')
            .filter(|s| !s.is_empty())
            .map(expand_tilde)
            .collect();
    }

    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(h) = &home {
        dirs.push(h.join(".icons"));
    }
    if let Some(data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        dirs.push(PathBuf::from(data_home).join("icons"));
    } else if let Some(h) = &home {
        dirs.push(h.join(".local/share/icons"));
    }

    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
    for entry in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(Path::new(entry).join("icons"));
    }
    dirs.push(PathBuf::from("/usr/share/pixmaps"));
    dirs
}

pub(crate) fn expand_tilde(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    PathBuf::from(path)
}

/// Extract `Inherits=` theme names from a freedesktop `index.theme` file.
pub(crate) fn parse_index_theme_inherits(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Inherits=") {
            for item in rest.split([',', ';']) {
                let name = item.trim();
                if !name.is_empty() {
                    out.push(name.to_string());
                }
            }
        }
    }
    out
}

/// Parse an Xcursor binary file and extract the image chunk whose nominal size is closest to
/// `target_size`.
#[must_use]
pub fn parse_xcursor(bytes: &[u8], target_size: u32) -> Option<LoadedCursor> {
    if bytes.len() < 16 || &bytes[0..4] != XCURSOR_MAGIC {
        return None;
    }
    let header_size = read_u32_le(bytes, 4)? as usize;
    let ntoc = read_u32_le(bytes, 12)? as usize;
    if header_size < 16 || header_size.saturating_add(ntoc.saturating_mul(12)) > bytes.len() {
        return None;
    }

    // Pick the first image TOC entry whose nominal size (`subtype`) is closest to `target_size`.
    let mut best: Option<(u32, usize)> = None;
    for i in 0..ntoc {
        let off = header_size + i * 12;
        let entry_type = read_u32_le(bytes, off)?;
        if entry_type != XCURSOR_IMAGE_TYPE {
            continue;
        }
        let nominal = read_u32_le(bytes, off + 4)?;
        let pos = read_u32_le(bytes, off + 8)? as usize;
        let dist = nominal.abs_diff(target_size);
        match best {
            Some((best_dist, _)) if dist >= best_dist => {}
            _ => best = Some((dist, pos)),
        }
    }

    let (_, pos) = best?;
    if pos.saturating_add(36) > bytes.len() {
        return None;
    }
    let chunk_header = read_u32_le(bytes, pos)? as usize;
    let chunk_type = read_u32_le(bytes, pos + 4)?;
    if chunk_header < 36 || chunk_type != XCURSOR_IMAGE_TYPE {
        return None;
    }
    let width = read_u32_le(bytes, pos + 16)?;
    let height = read_u32_le(bytes, pos + 20)?;
    let xhot = read_u32_le(bytes, pos + 24)?;
    let yhot = read_u32_le(bytes, pos + 28)?;
    if width == 0 || height == 0 || width > 1024 || height > 1024 {
        return None;
    }
    let pixel_offset = pos.checked_add(chunk_header)?;
    let pixel_bytes = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    let pixel_end = pixel_offset.checked_add(pixel_bytes)?;
    if pixel_end > bytes.len() {
        return None;
    }

    Some(LoadedCursor {
        width,
        height,
        hotspot_x: xhot.min(width) as i32,
        hotspot_y: yhot.min(height) as i32,
        argb8888: bytes[pixel_offset..pixel_end].to_vec(),
    })
}

fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let slice: [u8; 4] = bytes.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(slice))
}

/// Stable u64 signature distinguishing every `CursorIcon` + size combination for buffer caching.
#[must_use]
pub fn named_cursor_signature(icon: CursorIcon, nominal_size: u32) -> u64 {
    let name = icon.name();
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    // Keep high bit set so named signatures never collide with client surface buffer IDs.
    (1u64 << 63) | ((u64::from(nominal_size) & 0xFFFF) << 47) | (hash & 0x7FFF_FFFF_FFFF)
}

/// Candidate Xcursor file names (CSS/Wayland name + legacy X11 aliases) for each `CursorIcon`.
fn cursor_name_aliases(icon: CursorIcon) -> &'static [&'static str] {
    match icon {
        CursorIcon::Default => &["default", "left_ptr", "arrow", "top_left_arrow"],
        CursorIcon::ContextMenu => &["context-menu", "left_ptr"],
        CursorIcon::Help => &["help", "question_arrow", "whats_this"],
        CursorIcon::Pointer => &["pointer", "hand2", "hand1", "pointing_hand"],
        CursorIcon::Progress => &["progress", "left_ptr_watch", "half-busy"],
        CursorIcon::Wait => &["wait", "watch"],
        CursorIcon::Cell => &["cell", "plus"],
        CursorIcon::Crosshair => &["crosshair", "cross", "tcross"],
        CursorIcon::Text => &["text", "xterm", "ibeam"],
        CursorIcon::VerticalText => &["vertical-text", "xterm"],
        CursorIcon::Alias => &["alias", "dnd-link", "link"],
        CursorIcon::Copy => &["copy", "dnd-copy", "plus"],
        CursorIcon::Move => &["move", "fleur", "dnd-move", "all-scroll"],
        CursorIcon::NoDrop => &["no-drop", "dnd-no-drop", "not-allowed", "crossed_circle"],
        CursorIcon::NotAllowed => &["not-allowed", "crossed_circle", "forbidden"],
        CursorIcon::Grab => &["grab", "openhand", "hand1"],
        CursorIcon::Grabbing => &["grabbing", "closedhand", "dnd-move"],
        CursorIcon::EResize => &["e-resize", "right_side", "sb_h_double_arrow"],
        CursorIcon::NResize => &["n-resize", "top_side", "sb_v_double_arrow"],
        CursorIcon::NeResize => &["ne-resize", "top_right_corner", "nesw-resize"],
        CursorIcon::NwResize => &["nw-resize", "top_left_corner", "nwse-resize"],
        CursorIcon::SResize => &["s-resize", "bottom_side", "sb_v_double_arrow"],
        CursorIcon::SeResize => &["se-resize", "bottom_right_corner", "nwse-resize"],
        CursorIcon::SwResize => &["sw-resize", "bottom_left_corner", "nesw-resize"],
        CursorIcon::WResize => &["w-resize", "left_side", "sb_h_double_arrow"],
        CursorIcon::EwResize => &[
            "ew-resize",
            "sb_h_double_arrow",
            "h_double_arrow",
            "size_hor",
        ],
        CursorIcon::NsResize => &[
            "ns-resize",
            "sb_v_double_arrow",
            "v_double_arrow",
            "size_ver",
        ],
        CursorIcon::NeswResize => &["nesw-resize", "fd_double_arrow", "size_bdiag"],
        CursorIcon::NwseResize => &["nwse-resize", "bd_double_arrow", "size_fdiag"],
        CursorIcon::ColResize => &["col-resize", "split_h", "sb_h_double_arrow"],
        CursorIcon::RowResize => &["row-resize", "split_v", "sb_v_double_arrow"],
        CursorIcon::AllScroll => &["all-scroll", "fleur", "move"],
        CursorIcon::ZoomIn => &["zoom-in"],
        CursorIcon::ZoomOut => &["zoom-out"],
        _ => &["default", "left_ptr"],
    }
}

/// Crisp programmatic cursor fallback when no system Xcursor theme is installed.
#[must_use]
pub fn render_programmatic_cursor(icon: CursorIcon, nominal_size: u32) -> LoadedCursor {
    let size = nominal_size.clamp(16, 128);
    let mut buf = vec![0u8; (size * size * 4) as usize];
    let put = |buf: &mut [u8], x: i32, y: i32, b: u8, g: u8, r: u8, a: u8| {
        if x >= 0 && y >= 0 && (x as u32) < size && (y as u32) < size {
            let idx = ((y as u32 * size + x as u32) * 4) as usize;
            buf[idx] = b;
            buf[idx + 1] = g;
            buf[idx + 2] = r;
            buf[idx + 3] = a;
        }
    };
    let draw_outlined_rect = |buf: &mut [u8], x0: i32, y0: i32, x1: i32, y1: i32| {
        for y in y0..=y1 {
            for x in x0..=x1 {
                let border = x == x0 || x == x1 || y == y0 || y == y1;
                if border {
                    put(buf, x, y, 22, 22, 26, 255);
                } else {
                    put(buf, x, y, 252, 252, 255, 255);
                }
            }
        }
    };

    let s = size as i32;
    let mid = s / 2;

    match icon {
        CursorIcon::Text | CursorIcon::VerticalText => {
            // Crisp I-beam with top/bottom serifs.
            let pad = (s / 8).max(2);
            let serif = (s / 5).max(3);
            draw_outlined_rect(&mut buf, mid - 1, pad, mid + 1, s - pad - 1);
            draw_outlined_rect(&mut buf, mid - serif, pad, mid + serif, pad + 2);
            draw_outlined_rect(&mut buf, mid - serif, s - pad - 3, mid + serif, s - pad - 1);
            LoadedCursor {
                width: size,
                height: size,
                hotspot_x: mid,
                hotspot_y: mid,
                argb8888: buf,
            }
        }
        CursorIcon::Crosshair | CursorIcon::Cell => {
            let pad = (s / 8).max(2);
            draw_outlined_rect(&mut buf, mid - 1, pad, mid + 1, s - pad - 1);
            draw_outlined_rect(&mut buf, pad, mid - 1, s - pad - 1, mid + 1);
            LoadedCursor {
                width: size,
                height: size,
                hotspot_x: mid,
                hotspot_y: mid,
                argb8888: buf,
            }
        }
        CursorIcon::EwResize
        | CursorIcon::ColResize
        | CursorIcon::EResize
        | CursorIcon::WResize => {
            let pad = (s / 8).max(2);
            let head = (s / 5).max(4);
            draw_outlined_rect(&mut buf, pad + 2, mid - 2, s - pad - 3, mid + 2);
            for d in 0..=head {
                put(&mut buf, pad + d, mid - d, 22, 22, 26, 255);
                put(&mut buf, pad + d, mid + d, 22, 22, 26, 255);
                put(&mut buf, s - pad - 1 - d, mid - d, 22, 22, 26, 255);
                put(&mut buf, s - pad - 1 - d, mid + d, 22, 22, 26, 255);
                for y in (mid - d + 1)..(mid + d) {
                    put(&mut buf, pad + d, y, 252, 252, 255, 255);
                    put(&mut buf, s - pad - 1 - d, y, 252, 252, 255, 255);
                }
            }
            LoadedCursor {
                width: size,
                height: size,
                hotspot_x: mid,
                hotspot_y: mid,
                argb8888: buf,
            }
        }
        CursorIcon::NsResize
        | CursorIcon::RowResize
        | CursorIcon::NResize
        | CursorIcon::SResize => {
            let pad = (s / 8).max(2);
            let head = (s / 5).max(4);
            draw_outlined_rect(&mut buf, mid - 2, pad + 2, mid + 2, s - pad - 3);
            for d in 0..=head {
                put(&mut buf, mid - d, pad + d, 22, 22, 26, 255);
                put(&mut buf, mid + d, pad + d, 22, 22, 26, 255);
                put(&mut buf, mid - d, s - pad - 1 - d, 22, 22, 26, 255);
                put(&mut buf, mid + d, s - pad - 1 - d, 22, 22, 26, 255);
                for x in (mid - d + 1)..(mid + d) {
                    put(&mut buf, x, pad + d, 252, 252, 255, 255);
                    put(&mut buf, x, s - pad - 1 - d, 252, 252, 255, 255);
                }
            }
            LoadedCursor {
                width: size,
                height: size,
                hotspot_x: mid,
                hotspot_y: mid,
                argb8888: buf,
            }
        }
        _ => {
            // Classic modern pointer arrow with notch and dark outline, scaled cleanly to `size`.
            let h = (size * 5 / 6).max(14) as i32;
            let max_w = (h * 2 / 3).max(10);
            let notch_y = h * 3 / 4;
            for y in 0..h {
                let row_w = if y <= notch_y {
                    ((y + 1) * max_w / notch_y.max(1)).clamp(1, max_w)
                } else {
                    // Tapered stem below the notch.
                    let stem = (max_w / 3).max(3);
                    let t = (y - notch_y) * 2 / (h - notch_y).max(1);
                    (stem - t).max(2)
                };
                for x in 0..row_w {
                    let is_edge =
                        x == 0 || x + 1 == row_w || y + 1 == h || (y == notch_y && x >= max_w / 3);
                    if is_edge {
                        put(&mut buf, x, y, 22, 22, 26, 255);
                    } else {
                        put(&mut buf, x, y, 252, 252, 255, 255);
                    }
                }
            }
            LoadedCursor {
                width: size,
                height: size,
                hotspot_x: 0,
                hotspot_y: 0,
                argb8888: buf,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build_fake_xcursor(
        nominal: u32,
        w: u32,
        h: u32,
        xhot: u32,
        yhot: u32,
        px: [u8; 4],
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(XCURSOR_MAGIC);
        out.extend_from_slice(&16u32.to_le_bytes()); // header size
        out.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version
        out.extend_from_slice(&1u32.to_le_bytes()); // ntoc
        // TOC entry
        let chunk_pos = 16u32 + 12u32;
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&nominal.to_le_bytes());
        out.extend_from_slice(&chunk_pos.to_le_bytes());
        // Image chunk header (36 bytes)
        out.extend_from_slice(&36u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&nominal.to_le_bytes());
        out.extend_from_slice(&1u32.to_le_bytes()); // version
        out.extend_from_slice(&w.to_le_bytes());
        out.extend_from_slice(&h.to_le_bytes());
        out.extend_from_slice(&xhot.to_le_bytes());
        out.extend_from_slice(&yhot.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // delay
        for _ in 0..(w * h) {
            out.extend_from_slice(&px);
        }
        out
    }

    #[test]
    fn parses_xcursor_file_and_extracts_hotspot_and_pixels() {
        let bytes = build_fake_xcursor(24, 4, 4, 2, 1, [0x10, 0x20, 0x30, 0xFF]);
        let cursor = parse_xcursor(&bytes, 24).expect("parse valid xcursor");
        assert_eq!(cursor.width, 4);
        assert_eq!(cursor.height, 4);
        assert_eq!(cursor.hotspot_x, 2);
        assert_eq!(cursor.hotspot_y, 1);
        assert_eq!(&cursor.argb8888[0..4], &[0x10, 0x20, 0x30, 0xFF]);
        assert_eq!(&cursor.to_rgba8()[0..4], &[0x30, 0x20, 0x10, 0xFF]);
    }

    #[test]
    fn loads_theme_with_inherits_and_falls_back_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let child_dir = tmp.path().join("my-theme");
        let parent_dir = tmp.path().join("parent-theme/cursors");
        std::fs::create_dir_all(&child_dir).unwrap();
        std::fs::create_dir_all(&parent_dir).unwrap();
        std::fs::write(
            child_dir.join("index.theme"),
            "[Icon Theme]\nName=MyTheme\nInherits=parent-theme\n",
        )
        .unwrap();
        let bytes = build_fake_xcursor(24, 8, 8, 3, 4, [0x44, 0x55, 0x66, 0xFF]);
        std::fs::write(parent_dir.join("xterm"), &bytes).unwrap();

        let mut cache = CursorThemeCache::with_paths(
            "my-theme".to_string(),
            24,
            vec![tmp.path().to_path_buf()],
        );
        let text = cache.load(CursorIcon::Text, 24);
        assert_eq!((text.width, text.height), (8, 8));
        assert_eq!((text.hotspot_x, text.hotspot_y), (3, 4));

        // Unmatched cursor falls back to programmatic rasterization without panicking.
        let arrow = cache.load(CursorIcon::Default, 24);
        assert_eq!((arrow.width, arrow.height), (24, 24));
        assert!(arrow.argb8888.iter().any(|&b| b != 0));
    }

    #[test]
    fn named_cursor_signatures_distinguish_icons_and_sizes() {
        let a = named_cursor_signature(CursorIcon::Default, 24);
        let b = named_cursor_signature(CursorIcon::Text, 24);
        let c = named_cursor_signature(CursorIcon::Default, 48);
        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_ne!(b, c);
    }
}
