//! `triptape scan` on a folder it has scanned before refreshes the project in
//! place. Live Photo pairs the project already holds must survive that, even
//! when this scan's own rules would not find them (a pairing tool that named
//! the motion `<stem>-live.mov`), or the rescan turns each Live Photo into a
//! still plus a stray video.

use std::path::Path;
use std::process::Command;

use triptape_core::db::Db;
use triptape_core::process::Toolchain;
use triptape_core::types::AssetKind;

fn run(cmd: &mut Command) {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "{:?} failed: {}",
        cmd,
        String::from_utf8_lossy(&out.stderr)
    );
}

fn ffmpeg(args: &[&str], out: &Path) {
    run(Command::new(&Toolchain::global().ffmpeg.bin)
        .args(["-v", "error", "-y"])
        .args(args)
        .arg(out));
}

fn scan(folder: &Path, db: &Path, cache: &Path) {
    run(Command::new(env!("CARGO_BIN_EXE_triptape"))
        .env(
            "TRIPTAPE_SETTINGS",
            folder.parent().unwrap().join("no-settings.json"),
        )
        .args(["scan", "--folder"])
        .arg(folder)
        .arg("--db")
        .arg(db)
        .arg("--cache")
        .arg(cache));
}

#[test]
fn a_rescan_keeps_live_photo_pairs_it_would_not_find_itself() {
    let t = tempfile::tempdir().unwrap();
    let src = t.path().join("trip");
    std::fs::create_dir_all(&src).unwrap();
    for (i, colour) in ["red", "blue"].iter().enumerate() {
        ffmpeg(
            &[
                "-f",
                "lavfi",
                "-i",
                &format!("color=c={colour}:s=320x240:d=1"),
                "-frames:v",
                "1",
            ],
            &src.join(format!("IMG_000{i}.JPG")),
        );
    }
    // The motion half of IMG_0000, named the way a pairing tool names it.
    let motion = src.join("IMG_0000-live.mov");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=s=320x240:r=30:d=2",
            "-pix_fmt",
            "yuv420p",
        ],
        &motion,
    );
    let db_path = t.path().join("trip.db");
    let cache = t.path().join("cache");
    scan(&src, &db_path, &cache);

    // The scan alone leaves the motion as its own video; pair it by hand,
    // as the pairing tool does.
    let db = Db::open(&db_path).unwrap();
    let folder = std::fs::canonicalize(&src).unwrap();
    let project = db
        .project_for_folder(&folder.to_string_lossy())
        .unwrap()
        .expect("project");
    let assets = db.list_assets(&project.id).unwrap();
    assert_eq!(assets.len(), 3, "two stills and the loose motion");
    let mut still = assets
        .iter()
        .find(|a| a.path.ends_with("IMG_0000.JPG"))
        .unwrap()
        .clone();
    still.kind = AssetKind::LivePhoto;
    still.companion_path = Some(std::fs::canonicalize(&motion).unwrap());
    db.upsert_asset(&project.id, &still).unwrap();
    drop(db);

    scan(&src, &db_path, &cache);
    let db = Db::open(&db_path).unwrap();
    let assets = db.list_assets(&project.id).unwrap();
    let still = assets
        .iter()
        .find(|a| a.id == still.id)
        .expect("the still keeps its id");
    assert_eq!(still.kind, AssetKind::LivePhoto);
    assert!(still
        .companion_path
        .as_deref()
        .is_some_and(|p| p.ends_with("IMG_0000-live.mov")));
    assert!(
        !assets.iter().any(|a| a.path.ends_with("IMG_0000-live.mov")),
        "the motion came back as its own video"
    );
    assert_eq!(assets.len(), 2);
}
