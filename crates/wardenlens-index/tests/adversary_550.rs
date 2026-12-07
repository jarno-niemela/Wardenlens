//! #550 adversary: the `/proc/locks` helper shared by the index tests (`tests/common`) must list
//! the whole table when it spans several pages. A single `read(2)` of a `seq_file` returns about
//! one page, so a helper built on it silently truncates a table larger than that.
#![allow(
    clippy::unwrap_used,
    reason = "adversary tests: a failed setup step is a test failure"
)]

#[expect(dead_code, reason = "this test uses one function of the shared helper")]
mod common;

use common::proc_locks::own_lines_union;

#[test]
fn the_shared_helper_lists_all_two_hundred_held_flocks_across_pages() {
    // 200 flocks are ~10 KB of table, more than one 4 KiB page.
    // The union over several reads: one read is not a snapshot, so it may miss a line.
    let files: Vec<_> = (0..200).map(|_| tempfile::tempfile().unwrap()).collect();
    for f in &files {
        f.lock().unwrap();
    }
    let table = std::fs::read_to_string("/proc/locks").unwrap();
    let ours = own_lines_union("FLOCK").len();
    for f in &files {
        f.unlock().unwrap();
    }
    assert!(table.len() > 4096, "table is only {} bytes", table.len());
    assert_eq!(ours, 200, "the helper lists {ours}/200 held flocks");
}
