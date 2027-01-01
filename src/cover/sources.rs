use crate::cover::error::CoverArtError;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use blake3::Hasher;
use log::{debug, info, trace, warn};
use std::fs::{self, File};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const SUPPORTED_EXTENSIONS: [&str; 9] = [
    "jpg", "jpeg", "png", "bmp", "gif", "tiff", "tif", "webp", "heic",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArtSource {
    Url(String),
    File(PathBuf),
    Base64(String),
    Bytes(Vec<u8>),
}

impl ArtSource {
    pub fn from_art_url(url: &str) -> Option<Self> {
        trace!("Converting art URL to source: {}", url);

        if url.starts_with("data:image/") && url.contains("base64,") {
            return url.split("base64,").nth(1).map(|data| {
                debug!("Detected base64 encoded image data");
                Self::Base64(data.to_string())
            });
        }

        if url.starts_with("http://") || url.starts_with("https://") {
            debug!("Detected HTTP(S) URL");
            return Some(Self::Url(url.to_string()));
        }

        let path = if let Some(stripped) = url.strip_prefix("file://") {
            match urlencoding::decode(stripped) {
                Ok(dec) => dec.parse().ok(),
                Err(_) => return None,
            }
        } else {
            url.parse().ok()
        };

        path.map(|p| {
            debug!("Detected file path");
            Self::File(p)
        })
    }

    pub async fn materialize_bytes(&self) -> Result<Option<Vec<u8>>, CoverArtError> {
        match self {
            Self::Bytes(data) => Ok(Some(data.clone())),
            Self::Base64(data) => match STANDARD.decode(data.as_bytes()) {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) => {
                    warn!("Failed to decode base64 art payload: {}", e);
                    Ok(None)
                }
            },
            Self::File(path) => match tokio::fs::read(path).await {
                Ok(bytes) => Ok(Some(bytes)),
                Err(e) => {
                    warn!("Failed to read art file: {e}");
                    debug!("Failed to read art file {path:?}: {e}");
                    Ok(None)
                }
            },
            Self::Url(_) => Ok(None),
        }
    }

    pub fn cache_key(&self) -> Result<String, CoverArtError> {
        let mut hasher = Hasher::new();
        match self {
            Self::Url(url) => {
                hasher.update(b"mprisence-cover-url-v1\0");
                hasher.update(url.as_bytes());
            }
            Self::File(path) => {
                hasher.update(b"mprisence-cover-content-v2\0");
                hasher.update_reader(File::open(path)?)?;
            }
            Self::Base64(data) => {
                hasher.update(b"mprisence-cover-content-v2\0");
                let bytes = STANDARD
                    .decode(data.as_bytes())
                    .map_err(|e| CoverArtError::other(format!("invalid base64 cover art: {e}")))?;
                hasher.update(&bytes);
            }
            Self::Bytes(data) => {
                hasher.update(b"mprisence-cover-content-v2\0");
                hasher.update(data);
            }
        }
        Ok(hasher.finalize().to_hex().to_string())
    }
}

pub fn search_local_cover_art(
    directory: &Path,
    file_names: &[String],
    max_depth: usize,
) -> Result<Option<ArtSource>, CoverArtError> {
    let home_dir = dirs::home_dir();
    search_local_cover_art_with_home(directory, file_names, max_depth, home_dir.as_deref())
}

fn search_local_cover_art_with_home(
    directory: &Path,
    file_names: &[String],
    max_depth: usize,
    home_dir: Option<&Path>,
) -> Result<Option<ArtSource>, CoverArtError> {
    search_local_cover_art_with_dev(directory, file_names, max_depth, home_dir, |path| {
        #[cfg(unix)]
        {
            fs::metadata(path).ok().map(|meta| meta.dev())
        }
        #[cfg(not(unix))]
        {
            let _ = path;
            None
        }
    })
}

fn search_local_cover_art_with_dev(
    directory: &Path,
    file_names: &[String],
    max_depth: usize,
    home_dir: Option<&Path>,
    device_of: impl Fn(&Path) -> Option<u64>,
) -> Result<Option<ArtSource>, CoverArtError> {
    if !directory.exists() || !directory.is_dir() {
        debug!(
            "Directory does not exist or is not a directory: {:?}",
            directory
        );
        return Ok(None);
    }

    debug!(
        "Searching for cover art in directory: {:?} (max_depth: {})",
        directory, max_depth
    );
    trace!("Using file names: {:?}", file_names);

    let normalized_names: Vec<String> = file_names.iter().map(|s| s.to_lowercase()).collect();
    if normalized_names.is_empty() {
        return Ok(None);
    }

    let canonical_home =
        home_dir.map(|home| fs::canonicalize(home).unwrap_or_else(|_| home.to_path_buf()));
    let start_dev = device_of(directory);

    let mut current = directory.to_path_buf();
    for depth in 0..=max_depth {
        if let Some(ref home) = canonical_home {
            if is_same_dir(&current, home) {
                debug!(
                    "Stopping local cover search at home directory: {:?}",
                    current
                );
                break;
            }
        }

        if depth > 0 {
            if let Some(expected_dev) = start_dev {
                if device_of(&current) != Some(expected_dev) {
                    debug!(
                        "Stopping local cover search at mount boundary: {:?}",
                        current
                    );
                    break;
                }
            }
        }

        if let Some(file_path) = find_cover_in_dir(&current, &normalized_names) {
            info!("Found matching local cover art file: {:?}", file_path);
            return Ok(Some(ArtSource::File(file_path)));
        }

        if depth == max_depth {
            break;
        }

        match current.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => current = parent.to_path_buf(),
            _ => break,
        }
    }

    debug!(
        "No matching local cover art files found in directory: {:?}",
        directory
    );
    Ok(None)
}

fn is_same_dir(dir: &Path, canonical_home: &Path) -> bool {
    let canonical_dir = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    canonical_dir == canonical_home
}

fn find_cover_in_dir(dir: &Path, normalized_names: &[String]) -> Option<PathBuf> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(err) => {
            debug!("Failed to read directory {:?}: {}", dir, err);
            return None;
        }
    };

    let mut candidates: Vec<(usize, usize, String, PathBuf)> = Vec::new();
    for entry in entries.filter_map(|e| e.ok()) {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(file_stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        let Some(extension) = path.extension().and_then(|s| s.to_str()) else {
            continue;
        };

        let lower_stem = file_stem.to_lowercase();
        let Some(name_idx) = normalized_names.iter().position(|name| name == &lower_stem) else {
            continue;
        };
        let lower_ext = extension.to_lowercase();
        let Some(ext_idx) = SUPPORTED_EXTENSIONS
            .iter()
            .position(|ext| *ext == lower_ext)
        else {
            continue;
        };

        candidates.push((name_idx, ext_idx, file_name.to_string(), path));
    }

    candidates.sort_by(|a, b| (a.0, a.1, &a.2).cmp(&(b.0, b.1, &b.2)));

    candidates
        .into_iter()
        .map(|(_, _, _, path)| path)
        .find(|path| fs::metadata(path).is_ok_and(|meta| meta.is_file()))
}

#[cfg(test)]
mod tests {
    use super::ArtSource;
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use std::{fs, time::SystemTime};

    #[test]
    fn identical_content_has_same_cache_key_across_source_types() {
        let bytes = b"identical album cover".to_vec();
        let path = std::env::temp_dir().join(format!(
            "mprisence-cover-key-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::write(&path, &bytes).unwrap();

        let bytes_key = ArtSource::Bytes(bytes.clone()).cache_key().unwrap();
        let file_key = ArtSource::File(path.clone()).cache_key().unwrap();
        let base64_key = ArtSource::Base64(STANDARD.encode(&bytes))
            .cache_key()
            .unwrap();

        fs::remove_file(path).unwrap();
        assert_eq!(bytes_key, file_key);
        assert_eq!(bytes_key, base64_key);
    }

    #[test]
    fn different_content_has_different_cache_keys() {
        let first = ArtSource::Bytes(b"first".to_vec()).cache_key().unwrap();
        let second = ArtSource::Bytes(b"second".to_vec()).cache_key().unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn url_cache_keys_are_separate_from_content_keys() {
        let url = ArtSource::Url("https://cdn.example.com/cover.jpg".to_string())
            .cache_key()
            .unwrap();
        let content = ArtSource::Bytes(b"https://cdn.example.com/cover.jpg".to_vec())
            .cache_key()
            .unwrap();
        assert_ne!(url, content);
    }

    struct TempTree {
        root: std::path::PathBuf,
    }

    impl TempTree {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
            let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let root = std::env::temp_dir().join(format!(
                "mprisence-cover-search-{label}-{}-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                id
            ));
            fs::create_dir_all(&root).unwrap();
            Self { root }
        }

        fn dir(&self, rel: &str) -> std::path::PathBuf {
            let path = self.root.join(rel);
            fs::create_dir_all(&path).unwrap();
            path
        }

        fn file(&self, rel: &str) -> std::path::PathBuf {
            let path = self.root.join(rel);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).unwrap();
            }
            fs::write(&path, b"img").unwrap();
            path
        }
    }

    impl Drop for TempTree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn default_names() -> Vec<String> {
        ["cover", "folder", "front", "album", "art"]
            .iter()
            .map(|s| (*s).to_string())
            .collect()
    }

    #[test]
    fn flat_folder_finds_cover_at_depth_0_1_and_2() {
        let tree = TempTree::new("flat");
        let cover = tree.file("music/cover.jpg");
        let song_dir = tree.dir("music");

        for depth in [0, 1, 2] {
            let found = super::search_local_cover_art(&song_dir, &default_names(), depth).unwrap();
            assert_eq!(
                found,
                Some(ArtSource::File(cover.clone())),
                "flat folder failed at depth {depth}"
            );
        }
    }

    #[test]
    fn artist_folder_with_two_albums_never_searches_subfolders_or_siblings() {
        let tree = TempTree::new("two-albums");
        let artist = tree.dir("artist");
        let album1 = tree.dir("artist/album1");
        let _album2_cover = tree.file("artist/album2/cover.jpg");

        // Song in album1 must not find album2/cover.jpg at any depth.
        for depth in [0, 1, 2] {
            let found = super::search_local_cover_art(&album1, &default_names(), depth).unwrap();
            assert_eq!(
                found, None,
                "album1 unexpectedly found cover at depth {depth}"
            );
        }

        // Song directly in artist folder must not descend into album2/.
        for depth in [0, 1, 2] {
            let found = super::search_local_cover_art(&artist, &default_names(), depth).unwrap();
            assert_eq!(
                found, None,
                "artist unexpectedly found subfolder cover at depth {depth}"
            );
        }
    }

    #[test]
    fn two_disc_album_finds_parent_cover_at_depth_1_and_2_only() {
        let tree = TempTree::new("two-disc");
        let album_cover = tree.file("artist/album/cover.jpg");
        let disc1 = tree.dir("artist/album/Disc 1");

        assert_eq!(
            super::search_local_cover_art(&disc1, &default_names(), 0).unwrap(),
            None,
            "depth 0 must not look in parent"
        );
        for depth in [1, 2] {
            let found = super::search_local_cover_art(&disc1, &default_names(), depth).unwrap();
            assert_eq!(
                found,
                Some(ArtSource::File(album_cover.clone())),
                "two-disc parent cover failed at depth {depth}"
            );
        }
    }

    #[test]
    fn order_prefers_song_folder_then_file_names_then_extensions_deterministically() {
        let tree = TempTree::new("order");
        let parent_cover = tree.file("album/cover.jpg");
        let disc_folder = tree.file("album/Disc 1/folder.png");
        let disc1 = tree.dir("album/Disc 1");
        let names = default_names();

        // Song's own folder beats higher-priority name in parent folder.
        assert_eq!(
            super::search_local_cover_art(&disc1, &names, 2).unwrap(),
            Some(ArtSource::File(disc_folder.clone()))
        );

        // Within one folder, file_names order beats extension order.
        let cover_png = tree.file("album/Disc 1/COVER.PNG");
        assert_eq!(
            super::search_local_cover_art(&disc1, &names, 0).unwrap(),
            Some(ArtSource::File(cover_png.clone()))
        );

        // Same stem: extension order wins (jpg before jpeg before png).
        let cover_jpeg = tree.file("album/Disc 1/cover.JPEG");
        assert_eq!(
            super::search_local_cover_art(&disc1, &names, 0).unwrap(),
            Some(ArtSource::File(cover_jpeg))
        );
        let cover_jpg = tree.file("album/Disc 1/cover.jpg");
        assert_eq!(
            super::search_local_cover_art(&disc1, &names, 0).unwrap(),
            Some(ArtSource::File(cover_jpg.clone()))
        );

        // Repeated runs return the same file every time, even with case variants.
        let _upper_jpg = tree.file("album/Disc 1/Cover.jpg");
        let first = super::search_local_cover_art(&disc1, &names, 0).unwrap();
        for _ in 0..10 {
            assert_eq!(
                super::search_local_cover_art(&disc1, &names, 0).unwrap(),
                first
            );
        }

        // Parent still found when requested explicitly with no match in child.
        assert_eq!(
            super::search_local_cover_art(&tree.dir("album/Disc 2"), &names, 1).unwrap(),
            Some(ArtSource::File(parent_cover))
        );
    }

    #[test]
    fn skips_non_regular_files_and_accepts_same_folder_symlink() {
        let tree = TempTree::new("filetypes");
        let dir = tree.dir("album");
        let names = default_names();

        // Directory named cover.jpg must be skipped.
        tree.dir("album/cover.jpg");
        let fallback = tree.file("album/folder.png");
        assert_eq!(
            super::search_local_cover_art(&dir, &names, 0).unwrap(),
            Some(ArtSource::File(fallback.clone()))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Remove directory so we can test symlinks named cover.jpg.
            fs::remove_dir(dir.join("cover.jpg")).unwrap();

            // Broken symlink named cover.jpg must be skipped.
            symlink(dir.join("missing.jpg"), dir.join("cover.jpg")).unwrap();
            assert_eq!(
                super::search_local_cover_art(&dir, &names, 0).unwrap(),
                Some(ArtSource::File(fallback.clone()))
            );
            fs::remove_file(dir.join("cover.jpg")).unwrap();

            // Symlink to a directory named cover.jpg must be skipped.
            let target_dir = tree.dir("album/real_dir");
            symlink(&target_dir, dir.join("cover.jpg")).unwrap();
            assert_eq!(
                super::search_local_cover_art(&dir, &names, 0).unwrap(),
                Some(ArtSource::File(fallback.clone()))
            );
            fs::remove_file(dir.join("cover.jpg")).unwrap();

            // FIFO named cover.jpg must be skipped.
            let fifo_status = std::process::Command::new("mkfifo")
                .arg(dir.join("cover.jpg"))
                .status();
            if fifo_status.is_ok_and(|s| s.success()) {
                assert_eq!(
                    super::search_local_cover_art(&dir, &names, 0).unwrap(),
                    Some(ArtSource::File(fallback.clone()))
                );
                fs::remove_file(dir.join("cover.jpg")).unwrap();
            }

            // Symlink to a regular file in the same folder is accepted.
            let real = tree.file("album/artwork_source.jpg");
            let link = dir.join("cover.jpg");
            symlink(&real, &link).unwrap();
            assert_eq!(
                super::search_local_cover_art(&dir, &names, 0).unwrap(),
                Some(ArtSource::File(link))
            );
        }
    }

    #[test]
    fn stops_at_home_and_never_uses_file_directly_in_home() {
        let tree = TempTree::new("home-boundary");
        let home = tree.dir("home");
        let _home_cover = tree.file("home/cover.jpg");
        let music = tree.dir("home/Music");
        let album = tree.dir("home/Music/Artist/Album");
        let names = default_names();

        // Song directly in home must not pick home/cover.jpg.
        assert_eq!(
            super::search_local_cover_art_with_home(&home, &names, 0, Some(&home)).unwrap(),
            None
        );
        // Song in home/Music must stop before home/cover.jpg.
        assert_eq!(
            super::search_local_cover_art_with_home(&music, &names, 2, Some(&home)).unwrap(),
            None
        );
        // Deeply nested song inside home must still stop before home/cover.jpg.
        assert_eq!(
            super::search_local_cover_art_with_home(&album, &names, 10, Some(&home)).unwrap(),
            None
        );
        // Cover inside home/Music is still found when searching from home/Music/Artist/Album.
        let music_cover = tree.file("home/Music/cover.jpg");
        assert_eq!(
            super::search_local_cover_art_with_home(&album, &names, 2, Some(&home)).unwrap(),
            Some(ArtSource::File(music_cover))
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            // Symlink to home itself must also stop immediately.
            let home_link = tree.root.join("home-link");
            symlink(&home, &home_link).unwrap();
            assert_eq!(
                super::search_local_cover_art_with_home(&home_link, &names, 0, Some(&home))
                    .unwrap(),
                None
            );
        }
    }

    #[test]
    fn stops_at_mount_boundary_and_does_not_follow_subfolder_symlinks() {
        let tree = TempTree::new("mount-boundary");
        let _outer_cover = tree.file("outer/cover.jpg");
        let mount = tree.dir("outer/mount");
        let album = tree.dir("outer/mount/album");
        let names = default_names();

        // Simulate mount point at outer/mount (device 2) under outer (device 1).
        let found = super::search_local_cover_art_with_dev(&album, &names, 5, None, |path| {
            if path.starts_with(&mount) {
                Some(2)
            } else {
                Some(1)
            }
        })
        .unwrap();
        assert_eq!(found, None);

        // Cover directly on the mount root itself is still searched.
        let mount_cover = tree.file("outer/mount/cover.jpg");
        let found = super::search_local_cover_art_with_dev(&album, &names, 5, None, |path| {
            if path.starts_with(&mount) {
                Some(2)
            } else {
                Some(1)
            }
        })
        .unwrap();
        assert_eq!(found, Some(ArtSource::File(mount_cover)));

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let other = tree.dir("elsewhere");
            let _other_cover = tree.file("elsewhere/cover.jpg");
            let sub = tree.dir("sub_root");
            symlink(&other, sub.join("linked_album")).unwrap();
            assert_eq!(
                super::search_local_cover_art_with_home(&sub, &names, 2, None).unwrap(),
                None
            );
        }
    }

    #[test]
    fn default_local_search_depth_is_two() {
        assert_eq!(crate::config::Config::default().cover.local_search_depth, 2);
    }
}
