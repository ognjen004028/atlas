//! `atlas update`: version order, release notes, the checksum, finding the binary, and swapping it in.

use crate::update;

#[test]
fn versions_compare_as_numbers() {
    assert!(update::is_newer("0.10.0", "0.9.3"));
    assert!(update::is_newer("v0.3.0", "0.2.0"));
    assert!(update::is_newer("1.0", "0.9.9"));
    assert!(!update::is_newer("0.2.0", "0.2.0"));
    assert!(!update::is_newer("0.1.9", "0.2.0"));
    assert!(!update::is_newer("nightly", "0.2.0"), "what does not parse is never newer");
}

#[test]
fn notes_are_the_changelog_part_of_the_release_body() {
    let body = "## Release Notes\r\n\r\n### Added\r\n- a thing\r\n\r\n## Install atlas 0.3.0\r\n\r\ncurl ...";
    assert_eq!(update::notes_of(body), "### Added\n- a thing");
    assert_eq!(update::notes_of("just text"), "just text");
}

#[test]
fn the_checksum_must_match() {
    // sha256 of "abc"
    let sum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *atlas-x.zip";
    assert!(update::verify(b"abc", sum).is_ok());
    assert!(update::verify(b"abc", &sum.to_uppercase()).is_ok());
    let err = update::verify(b"abd", sum).unwrap_err().to_string();
    assert!(err.contains("checksum mismatch") && err.contains("nothing was replaced"), "{err}");
    assert!(update::verify(b"abc", "").is_err());
}

#[test]
fn a_download_that_is_not_the_expected_atlas_is_refused() {
    // Any program will do: it runs, but it is not atlas.
    let git = if cfg!(windows) { "git.exe" } else { "git" };
    let err = update::check_version(std::path::Path::new(git), "0.8.0").unwrap_err().to_string();
    assert!(err.contains("does not run as atlas"), "{err}");
    let dir = temp("broken");
    let broken = dir.join(if cfg!(windows) { "atlas.exe" } else { "atlas" });
    std::fs::write(&broken, "not a program").unwrap();
    assert!(update::check_version(&broken, "0.8.0").is_err());
}

#[test]
fn updates_install_by_themselves_only_where_they_should() {
    let dir = temp("auto");
    let exe = dir.join("bin").join("atlas.exe");
    let go = |on, installed| update::should_install("0.9.0", on, installed, &exe);
    assert_eq!(go(true, None), update::asset().is_some());
    assert_eq!(go(true, Some("0.8.0")), update::asset().is_some(), "an even newer release came out");
    assert!(!go(true, Some("0.9.0")), "in place already: never the same one again at every check");
    assert!(!go(false, None), "check_updates = false");
    std::fs::write(dir.join("CACHEDIR.TAG"), "").unwrap();
    assert!(!go(true, None), "a build in a cargo target folder is the developer's own");
}

#[test]
fn every_released_platform_has_an_asset() {
    if cfg!(any(windows, target_os = "linux", all(target_os = "macos", target_arch = "aarch64"))) {
        let a = update::asset().expect("an asset for this platform");
        assert!(a.ends_with(if cfg!(windows) { ".zip" } else { ".tar.gz" }), "{a}");
    }
}

fn temp(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("atlas-test-update-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_binary_is_found_flat_or_in_a_folder() {
    let name = if cfg!(windows) { "atlas.exe" } else { "atlas" };
    let flat = temp("flat");
    std::fs::write(flat.join("README.md"), "").unwrap();
    std::fs::write(flat.join(name), "bin").unwrap();
    assert_eq!(update::find_binary(&flat, name), Some(flat.join(name)));

    let nested = temp("nested");
    std::fs::create_dir_all(nested.join("atlas-target")).unwrap();
    std::fs::write(nested.join("atlas-target").join("atlas.example.toml"), "").unwrap();
    std::fs::write(nested.join("atlas-target").join(name), "bin").unwrap();
    assert_eq!(update::find_binary(&nested, name), Some(nested.join("atlas-target").join(name)));

    assert_eq!(update::find_binary(&temp("empty"), name), None);
}

#[test]
fn replace_swaps_the_binary_and_cleans_up_what_it_set_aside() {
    let dir = temp("replace");
    let exe = dir.join("atlas.exe");
    std::fs::write(&exe, "old").unwrap();
    std::fs::write(dir.join("atlas.example.toml"), "keep").unwrap();
    std::fs::write(dir.join("atlas.exe.notes.old"), "keep").unwrap();
    let new = dir.join("downloaded");
    std::fs::write(&new, "new").unwrap();

    update::replace(&exe, &new).unwrap();
    assert_eq!(std::fs::read_to_string(&exe).unwrap(), "new");
    let mut left: Vec<String> =
        std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    assert_eq!(left, ["atlas.example.toml", "atlas.exe", "atlas.exe.notes.old", "downloaded"], "only <time>.old goes");

    // One set aside by an earlier update, which a running process held then, goes on the next start.
    std::fs::write(dir.join("atlas.exe.1797000000.old"), "older").unwrap();
    update::clean_up(&exe);
    assert!(!dir.join("atlas.exe.1797000000.old").exists());
    assert!(dir.join("atlas.exe.notes.old").exists());
}

#[cfg(unix)]
#[test]
fn the_new_binary_is_executable() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp("mode");
    let exe = dir.join("atlas");
    std::fs::write(&exe, "old").unwrap();
    let new = dir.join("downloaded");
    std::fs::write(&new, "new").unwrap();
    update::replace(&exe, &new).unwrap();
    assert_eq!(std::fs::metadata(&exe).unwrap().permissions().mode() & 0o777, 0o755);
}
