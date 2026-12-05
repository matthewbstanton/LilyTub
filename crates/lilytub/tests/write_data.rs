//! `boot::write_data` writes the same tree as `crates/lilytub/data`.
#![cfg(feature = "embedded-data")]

use std::path::{Path, PathBuf};

fn files(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(root, &path, out);
        } else if path.file_name().is_some_and(|name| name != "GNUmakefile" && name != ".DS_Store") {
            out.push(path.strip_prefix(root).unwrap().to_path_buf());
        }
    }
}

#[test]
fn writes_the_data_tree() {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
    let target = std::env::temp_dir().join(format!("lilytub-write-data-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&target);
    lilytub::boot::write_data(&target).unwrap();

    let (mut expected, mut written) = (Vec::new(), Vec::new());
    files(&source, &source, &mut expected);
    files(&target, &target, &mut written);
    expected.sort();
    written.sort();
    assert_eq!(expected, written);
    for rel in &expected {
        assert_eq!(std::fs::read(source.join(rel)).unwrap(), std::fs::read(target.join(rel)).unwrap(), "{}", rel.display());
    }
    assert!(target.join("scm/lily/lily.scm").is_file());
    std::fs::remove_dir_all(&target).unwrap();
}
