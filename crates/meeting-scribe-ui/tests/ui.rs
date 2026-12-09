// SPDX-License-Identifier: GPL-3.0-or-later
//! Headless UI test: runs the real window against Slint's testing backend (no display needed).
#![cfg(not(any(target_os = "android", target_os = "ios")))]

#[test]
fn saving_a_note_persists_it() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();

    let ui = meeting_scribe_ui::build_window(dir.path().into()).unwrap();
    assert_eq!(ui.get_launches(), 1);
    ui.invoke_save("hello".into());
    assert_eq!(ui.get_status(), "Saved");
    drop(ui);

    let ui = meeting_scribe_ui::build_window(dir.path().into()).unwrap();
    assert_eq!(ui.get_launches(), 2);
    assert_eq!(ui.get_note(), "hello");
}
