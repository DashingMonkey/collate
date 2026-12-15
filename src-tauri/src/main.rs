#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::process::ExitCode;

#[cfg(windows)]
fn attach_parent_console_if_interactive(args: &[std::ffi::OsString]) {
    // MCP stdio 与 Agent JSON Hook 必须保持重定向管道原样，绝不附加父进程控制台。
    if collate_cli::is_stdio_protocol_invocation(args) {
        return;
    }

    const STD_INPUT_HANDLE: u32 = (-10_i32) as u32;
    const STD_OUTPUT_HANDLE: u32 = (-11_i32) as u32;
    const STD_ERROR_HANDLE: u32 = (-12_i32) as u32;
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const FILE_TYPE_UNKNOWN: u32 = 0;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetStdHandle(n_std_handle: u32) -> isize;
        fn SetStdHandle(n_std_handle: u32, h_handle: isize) -> i32;
        fn GetFileType(h_file: isize) -> u32;
        fn AttachConsole(dw_process_id: u32) -> i32;
    }

    fn valid_std_handle(handle_id: u32) -> Option<isize> {
        let handle = unsafe { GetStdHandle(handle_id) };
        if handle == 0 || handle == -1 {
            return None;
        }
        if unsafe { GetFileType(handle) != FILE_TYPE_UNKNOWN } {
            Some(handle)
        } else {
            None
        }
    }

    let orig_in = valid_std_handle(STD_INPUT_HANDLE);
    let orig_out = valid_std_handle(STD_OUTPUT_HANDLE);
    let orig_err = valid_std_handle(STD_ERROR_HANDLE);

    // 只要 stdout 或 stderr 存在任一未重定向句柄，就附加父进程控制台，
    // 并在附加后立即恢复先前已重定向的 stdin/stdout/stderr 句柄，
    // 避免 `Collate.exe review --format json > out.json` 丢 stderr 日志或破坏重定向文件/管道。
    if orig_out.is_none() || orig_err.is_none() {
        let attached = unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } != 0;
        if attached {
            unsafe {
                if let Some(h) = orig_in {
                    let _ = SetStdHandle(STD_INPUT_HANDLE, h);
                }
                if let Some(h) = orig_out {
                    let _ = SetStdHandle(STD_OUTPUT_HANDLE, h);
                }
                if let Some(h) = orig_err {
                    let _ = SetStdHandle(STD_ERROR_HANDLE, h);
                }
            }
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    if collate_cli::should_dispatch_cli(&args) {
        #[cfg(windows)]
        attach_parent_console_if_interactive(&args);
        return collate_cli::run_cli_from_args(args);
    }

    collate_app_lib::run();
    ExitCode::SUCCESS
}
