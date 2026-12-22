//! `lean-ide-bridge`: the Linux helper that the Windows app runs inside WSL. See `wsl.rs`.
#[cfg(target_os = "linux")]
fn main() {
    if lean_ide::terminal_bridge::main_if_requested() { return; }
    if lean_ide::agent_process::worker_main_if_requested() {
        return;
    }
    lean_ide::wsl::helper::main()
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("lean-ide-bridge only runs on Linux.");
    std::process::exit(1);
}
