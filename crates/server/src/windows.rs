//! The portable ZIP names this binary IA2.exe. A normal server.exe or
//! an explicit command line retains the same interface as the Unix hosts.
use super::Cli;
use anyhow::{ensure, Context, Result};
use std::{
    env, fs,
    io::{IsTerminal, Write},
    net::{Ipv4Addr, SocketAddr},
    os::windows::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

pub(super) fn configure(cli: Cli) -> Result<Option<Cli>> {
    let exe = env::current_exe()?;
    if env::args_os().len() != 1
        || !exe
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case("IA2.exe"))
    {
        return Ok(Some(cli));
    }

    let root = exe.parent().context("missing IA2 folder")?;
    portable(root, cli).inspect_err(|error| {
        // Explorer closes the console as soon as startup fails. Keep the
        // cause visible, without blocking a caller that captures stderr.
        if browser_enabled() && std::io::stderr().is_terminal() {
            use windows_sys::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR};
            let message: Vec<u16> = format!(
                "{error:#}\n\n请将整个 ZIP 解压到可写目录。\n\
                 Extract the entire ZIP to a writable folder.\n\
                 書き込み可能なフォルダーに ZIP をすべて展開してください。\0"
            )
            .encode_utf16()
            .collect();
            // SAFETY: both strings are NUL-terminated and live for this call.
            unsafe {
                MessageBoxW(
                    std::ptr::null_mut(),
                    message.as_ptr(),
                    windows_sys::w!("IA2"),
                    MB_ICONERROR,
                );
            }
        }
    })
}

fn portable(root: &Path, mut cli: Cli) -> Result<Option<Cli>> {
    for file in ["web/index.html", "web/hmi.html", "bin/lsp-launcher.exe"] {
        ensure!(
            root.join(file).is_file(),
            "Extract the entire IA2 ZIP before starting. Missing {file}"
        );
    }
    let home = root.join("state");
    fs::create_dir_all(&home)
        .with_context(|| format!("IA2 needs a writable folder at {}", home.display()))?;
    let Some(owner) = claim_workspace(&home)? else {
        return Ok(None);
    };
    seed_examples(root, &home)?;
    // Before spawning runtime threads. Do not inherit the user's active
    // project, external language server or additional browser origins.
    env::set_var("IA2_HOME", &home);
    env::set_var("LSP_LAUNCHER", root.join("bin/lsp-launcher.exe"));
    env::remove_var(ia2_http::ALLOWED_ORIGINS_ENV);
    env::set_var("IA2_PRINT_LISTEN_ADDR", "url");
    env::set_var("RUST_LOG", "warn");
    env::set_current_dir(&home)?;
    cli.desktop = Some(owner);
    cli.bind = "127.0.0.1:0".into();
    cli.static_dir = Some(root.join("web"));
    cli.library_dir = Some(root.join("library"));
    cli.demo_modbus_addr = Some(String::new());
    Ok(Some(cli))
}

/// A second double-click must not start another controller for the same
/// workspace. The kernel releases the sole writer on exit, even after a
/// crash. Read a rendezvous address only while another owner has the file.
fn claim_workspace(home: &Path) -> Result<Option<fs::File>> {
    use windows_sys::Win32::{
        Foundation::ERROR_SHARING_VIOLATION,
        Storage::FileSystem::{FILE_FLAG_DELETE_ON_CLOSE, FILE_SHARE_READ},
    };
    let path = home.join("ide.addr");
    let start = Instant::now();
    loop {
        match fs::File::options()
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(FILE_SHARE_READ)
            .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
            .open(&path)
        {
            Ok(file) => return Ok(Some(file)),
            Err(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => {}
            Err(e) => return Err(e.into()),
        }
        if let Some(addr) = fs::read_to_string(&path)
            .ok()
            .and_then(|text| text.strip_suffix('\n')?.parse::<SocketAddr>().ok())
            .filter(|addr| addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0)
        {
            println!("http://{addr}/");
            if browser_enabled() && !open_browser(addr) {
                manual();
            }
            return Ok(None);
        }
        ensure!(
            start.elapsed() < Duration::from_secs(15),
            "IA2 is still starting in this folder"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn seed_examples(root: &Path, home: &Path) -> Result<()> {
    let projects = home.join("projects");
    if projects.is_dir() {
        return Ok(());
    }
    // Publish both examples together. Never overwrite an edited example
    // or restore one which the user deliberately removed.
    let stage = tempfile::tempdir_in(home)?;
    for name in ["native_writes", "native_faults"] {
        let source = root.join("examples").join(name);
        ensure!(
            source.join("project.toml").is_file(),
            "missing example {name}"
        );
        copy_tree(&source, &stage.path().join(name))?;
    }
    match fs::rename(stage.path(), &projects) {
        Ok(()) => Ok(()),
        Err(_) if projects.is_dir() => Ok(()), // concurrent first start
        Err(error) => Err(error.into()),
    }
}

fn copy_tree(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir(target)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let dest = target.join(entry.file_name());
        let kind = entry.file_type()?;
        if kind.is_dir() {
            copy_tree(&entry.path(), &dest)?;
        } else {
            ensure!(kind.is_file(), "unexpected link in example");
            fs::copy(entry.path(), dest)?;
        }
    }
    Ok(())
}

fn browser_enabled() -> bool {
    env::var_os("IA2_NO_BROWSER").as_deref() != Some("1".as_ref())
}

fn manual() {
    eprintln!("请打开上方网址。Open the URL above. 上の URL を開いてください。");
}

pub(super) fn ready(mut owner: &fs::File, local: SocketAddr) -> Result<()> {
    owner.write_all(format!("{local}\n").as_bytes())?;
    eprintln!("按 Ctrl+C 停止。Press Ctrl+C to stop. Ctrl+C で停止します。");
    if !browser_enabled() {
        return Ok(());
    }
    // The default browser may take time to start. Accept HTTP requests
    // immediately. Keep the printed URL usable if no browser is registered.
    if std::thread::Builder::new()
        .name("open-ide".into())
        .spawn(move || {
            if !open_browser(local) {
                manual();
            }
        })
        .is_err()
    {
        manual();
    }
    Ok(())
}

fn open_browser(local: SocketAddr) -> bool {
    use windows_sys::Win32::{
        System::Com::{
            CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        },
        UI::{
            Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let url: Vec<_> = format!("http://{local}/\0").encode_utf16().collect();
    let mut open = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        // This thread has no message pump. Finish the shell hand-off
        // before exiting. No process handle is requested.
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpFile: url.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..Default::default()
    };
    // SAFETY: dedicated thread, paired COM init/uninit. The NUL-terminated
    // loopback URL stays live until the synchronous shell call returns.
    unsafe {
        if CoInitializeEx(
            std::ptr::null(),
            (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32,
        ) < 0
        {
            return false;
        }
        let launched = ShellExecuteExW(&mut open) != 0;
        CoUninitialize();
        launched
    }
}
