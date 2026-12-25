//! D-483: a theme's cache key stays inside the theme.

#![cfg(unix)]

use crate::extract::liquid::theme_of;
use crate::extract::xaml::Scan;
use crate::testutil::TempDir;

#[test]
fn a_folder_linked_out_of_the_theme_is_no_part_of_the_digest() {
    let outside = TempDir::new();
    let root = TempDir::new();
    root.write("layout/theme.liquid", b"");
    std::os::unix::fs::symlink(outside.path(), root.path().join("assets")).expect("symlink");
    let digest = || {
        let scan = Scan::new(root.path(), &[]);
        let theme = theme_of(&scan, "layout/theme.liquid").expect("theme");
        theme.digest().to_string()
    };
    let before = digest();
    outside.write("x.js", b"");
    assert_eq!(digest(), before);
}
