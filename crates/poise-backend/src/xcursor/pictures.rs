//! Every picture of the pointer theme, to tell whether an app's pointer is one of them.

use std::collections::hash_map::DefaultHasher;
use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{Hash, Hasher};
use std::path::PathBuf;

use smithay::input::pointer::CursorIcon;

use super::{LoadedCursor, image_entries, parse_image, parse_index_theme_inherits};

/// A pointer of the theme, whatever its size.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemedPointer {
    Icon(CursorIcon),
    /// The picture that an X11 app shows.
    Picture(ThemePicture),
}

impl ThemedPointer {
    /// Tells every pointer and size from the others. The highest bit is set, so it is never the id
    /// of a client's buffer.
    #[must_use]
    pub fn signature(&self, nominal_size: u32) -> u64 {
        (1 << 63) | hash_of(&(self, nominal_size))
    }
}

/// One frame of one file of the theme.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ThemePicture {
    file: usize,
    frame: usize,
    /// Tells the files of one [`ThemePictures`] from those of the next.
    path_hash: u64,
}

#[derive(Debug)]
struct ThemeFile {
    path: PathBuf,
    /// The first frame of each nominal size.
    sizes: Vec<(u32, PictureSize)>,
}

/// The size and hot spot of a picture, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PictureSize {
    pub size: (u32, u32),
    pub hotspot: (i32, i32),
}

impl From<&LoadedCursor> for PictureSize {
    fn from(image: &LoadedCursor) -> Self {
        Self {
            size: (image.width, image.height),
            hotspot: (image.hotspot_x, image.hotspot_y),
        }
    }
}

/// Every picture of a pointer theme, by its size, hot spot and pixels.
#[derive(Debug, Default)]
pub struct ThemePictures {
    files: Vec<ThemeFile>,
    pictures: HashMap<u64, ThemePicture>,
}

impl ThemePictures {
    /// Read the themes `names`, those they inherit, and then every other one: a toolkit can have a
    /// theme setting of its own (Chromium asks GTK first). This reads some megabytes.
    #[must_use]
    pub fn read(names: &[String], search_dirs: &[PathBuf]) -> Self {
        let mut found = Self::default();
        let mut queue = VecDeque::from(names.to_vec());
        let mut others = search_dirs
            .iter()
            .flat_map(|dir| std::fs::read_dir(dir).into_iter().flatten().flatten())
            .filter(|theme| theme.path().join("cursors").is_dir())
            .filter_map(|theme| theme.file_name().into_string().ok())
            .collect::<Vec<_>>();
        others.sort_unstable();
        let mut others = others.into_iter();
        let mut themes = HashSet::new();
        let mut seen = HashSet::new();
        while let Some(theme) = queue.pop_front().or_else(|| others.next()) {
            if !themes.insert(theme.clone()) {
                continue;
            }
            for dir in search_dirs.iter().map(|d| d.join(&theme)) {
                if let Ok(index) = std::fs::read_to_string(dir.join("index.theme")) {
                    queue.extend(parse_index_theme_inherits(&index));
                }
                let entries = std::fs::read_dir(dir.join("cursors"));
                let mut entries: Vec<_> = entries.into_iter().flatten().flatten().collect();
                entries.sort_by_key(std::fs::DirEntry::file_name);
                for entry in entries {
                    // Most names are links to another one.
                    if let Ok(path) = entry.path().canonicalize()
                        && seen.insert(path.clone())
                    {
                        found.add(path);
                    }
                }
            }
        }
        found
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.pictures.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.pictures.is_empty()
    }

    fn add(&mut self, path: PathBuf) {
        let Ok(bytes) = std::fs::read(&path) else {
            return;
        };
        let (file, path_hash) = (self.files.len(), hash_of(&path));
        let mut frames: HashMap<u32, usize> = HashMap::new();
        let mut sizes = Vec::new();
        for (nominal, at) in image_entries(&bytes).unwrap_or_default() {
            let next = frames.entry(nominal).or_default();
            let frame = *next;
            *next += 1;
            if let Some(image) = parse_image(&bytes, at) {
                if frame == 0 {
                    sizes.push((nominal, PictureSize::from(&image)));
                }
                let picture = ThemePicture {
                    file,
                    frame,
                    path_hash,
                };
                self.pictures.entry(image_key(&image)).or_insert(picture);
            }
        }
        self.files.push(ThemeFile { path, sizes });
    }

    /// The theme's picture that is exactly `image`.
    #[must_use]
    pub fn find(&self, image: &LoadedCursor) -> Option<ThemePicture> {
        self.pictures.get(&image_key(image)).copied()
    }

    /// `picture` in the size closest to `nominal_size`.
    #[must_use]
    pub fn load(&self, picture: ThemePicture, nominal_size: u32) -> Option<LoadedCursor> {
        let bytes = std::fs::read(&self.file(picture)?.path).ok()?;
        super::parse_xcursor_frame(&bytes, nominal_size, picture.frame)
    }

    /// The size that [`Self::load`] gives.
    #[must_use]
    pub fn size_of(&self, picture: ThemePicture, nominal_size: u32) -> Option<PictureSize> {
        let sizes = self.file(picture)?.sizes.iter();
        let closest = sizes.min_by_key(|(nominal, _)| nominal.abs_diff(nominal_size));
        closest.map(|(_, size)| *size)
    }

    fn file(&self, picture: ThemePicture) -> Option<&ThemeFile> {
        let file = self.files.get(picture.file)?;
        (hash_of(&file.path) == picture.path_hash).then_some(file)
    }
}

fn hash_of<T: Hash + ?Sized>(value: &T) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn image_key(image: &LoadedCursor) -> u64 {
    let hotspot = (image.hotspot_x, image.hotspot_y);
    hash_of(&(image.width, image.height, hotspot, &image.argb8888))
}

#[cfg(test)]
mod tests {
    use super::super::tests::fake_xcursor;
    use super::super::{image_entries, parse_image};
    use super::*;

    #[test]
    fn a_theme_picture_is_known_and_comes_in_other_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let cursors = dir.path().join("theme/cursors");
        std::fs::create_dir_all(&cursors).unwrap();
        // Two frames in each of two sizes.
        let file = fake_xcursor(&[
            (24, 24, 24, 3, 4, [1; 4]),
            (24, 24, 24, 3, 4, [2; 4]),
            (48, 48, 48, 6, 8, [3; 4]),
            (48, 48, 48, 6, 8, [4; 4]),
        ]);
        std::fs::write(cursors.join("watch"), &file).unwrap();
        std::os::unix::fs::symlink("watch", cursors.join("wait")).unwrap();

        let other = dir.path().join("other/cursors");
        std::fs::create_dir_all(&other).unwrap();
        let picture = (32, 32, 32, 0, 0, [9; 4]);
        std::fs::write(other.join("left_ptr"), fake_xcursor(&[picture])).unwrap();

        let pictures = ThemePictures::read(&["theme".into()], &[dir.path().to_path_buf()]);
        assert_eq!(pictures.files.len(), 2, "a link is not read again");
        assert_eq!(pictures.len(), 5, "both themes");
        let second = parse_image(&file, image_entries(&file).unwrap()[1].1).unwrap();
        let found = pictures.find(&second).expect("the theme's picture");
        let large = pictures.load(found, 50).unwrap();
        assert_eq!((large.width, large.hotspot_x, large.hotspot_y), (48, 6, 8));
        assert_eq!(pictures.size_of(found, 50), Some(PictureSize::from(&large)));
        assert_eq!(large.argb8888[..4], [4; 4], "the same frame");

        let mut own = second.clone();
        own.argb8888[0] ^= 1;
        assert_eq!(pictures.find(&own), None, "the app's own picture");
        let moved = LoadedCursor {
            hotspot_x: 0,
            ..second
        };
        assert_eq!(pictures.find(&moved), None, "another hot spot");
    }
}
