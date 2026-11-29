//! The bundled typefaces every keepsake shares: Source Serif 4 for titles
//! and captions, Source Sans 3 for labels and datelines (SIL Open Font
//! License; see `resources/fonts`). They are embedded in the binary and
//! written once to the user's cache, where Typst (`--font-path`) and libass
//! (`fontsdir`) read them, so the film, the reels and the book look the
//! same on any machine. If that directory cannot be written, renderers fall
//! back to the system fonts named after these in each stack.

use std::path::{Path, PathBuf};

/// Family name of the bundled sans, as libass's `force_style` names it.
pub const SANS: &str = "Source Sans 3";

/// The bundled font files, by the name each is written under.
const FILES: [(&str, &[u8]); 6] = [
    (
        "SourceSerif4-Regular.ttf",
        include_bytes!("../../../../resources/fonts/SourceSerif4-Regular.ttf"),
    ),
    (
        "SourceSerif4-It.ttf",
        include_bytes!("../../../../resources/fonts/SourceSerif4-It.ttf"),
    ),
    (
        "SourceSerif4-Semibold.ttf",
        include_bytes!("../../../../resources/fonts/SourceSerif4-Semibold.ttf"),
    ),
    (
        "SourceSerif4-SemiboldIt.ttf",
        include_bytes!("../../../../resources/fonts/SourceSerif4-SemiboldIt.ttf"),
    ),
    (
        "SourceSans3-Regular.ttf",
        include_bytes!("../../../../resources/fonts/SourceSans3-Regular.ttf"),
    ),
    (
        "SourceSans3-Semibold.ttf",
        include_bytes!("../../../../resources/fonts/SourceSans3-Semibold.ttf"),
    ),
];

/// The directory holding the bundled fonts, written on first use; `None`
/// (renderers then fall back to system fonts) when it cannot be.
pub fn dir() -> Option<&'static Path> {
    static DIR: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| {
        // The user's own cache, not a shared temp dir another user could
        // plant fonts or symlinks in.
        let dir = dirs::cache_dir()?
            .join(triptape_core::settings::APP_IDENTIFIER)
            .join("fonts")
            .join(env!("CARGO_PKG_VERSION"));
        std::fs::create_dir_all(&dir).ok()?;
        for (name, bytes) in FILES {
            let path = dir.join(name);
            let fresh = std::fs::metadata(&path)
                .is_ok_and(|m| m.is_file() && m.len() == bytes.len() as u64);
            if !fresh {
                // Write beside, then rename: another export may be reading.
                let tmp = dir.join(format!("{name}.{}", std::process::id()));
                // A fresh file, never following whatever sits at `tmp`.
                let _ = std::fs::remove_file(&tmp);
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&tmp)
                    .ok()?;
                let written = std::io::Write::write_all(&mut f, bytes);
                drop(f);
                if written.is_err() || std::fs::rename(&tmp, &path).is_err() {
                    let _ = std::fs::remove_file(&tmp);
                    return None;
                }
            }
        }
        Some(dir)
    })
    .as_deref()
}

/// Typst arguments that search the bundled fonts before the system's
/// (none when [`dir`] is unavailable).
pub fn typst_args() -> Vec<std::ffi::OsString> {
    dir()
        .map(|d| vec!["--font-path".into(), d.into()])
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_every_bundled_font() {
        let d = dir().expect("font dir");
        for (name, bytes) in FILES {
            assert_eq!(std::fs::read(d.join(name)).unwrap(), bytes, "{name}");
        }
    }

    #[test]
    fn typst_args_point_at_the_font_dir() {
        let d = dir().expect("font dir");
        assert_eq!(
            typst_args(),
            vec!["--font-path".into(), d.as_os_str().to_owned()]
        );
    }
}
