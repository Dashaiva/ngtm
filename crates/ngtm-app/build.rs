fn main() {
    // Owner 2026-12-13: exe icon resources - desktop icon (id 101) + tray icon
    // (id 102, must match ngtm-platform shell.rs TRAY_ICON_RES_ID).
    match embed_resource::compile("ngtm.rc", embed_resource::NONE) {
        embed_resource::CompilationResult::Ok | embed_resource::CompilationResult::NotWindows => {}
        _ => panic!("icon resource compilation failed (is rc.exe available?)"),
    }
}