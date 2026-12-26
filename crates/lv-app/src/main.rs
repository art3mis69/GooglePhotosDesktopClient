mod app;
mod cli;
mod image_color;
mod theme;
mod video_client;

use app::LocalViewApp;
use gpui::{
    AppContext, Bounds, QuitMode, TaskExt, TitlebarOptions, WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;
use lv_core::AppSettings;
use std::path::PathBuf;

fn main() {
    // Global options are parsed before deciding between CLI and GUI mode.
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut rest: Vec<String> = Vec::new();
    let mut data_dir_override: Option<PathBuf> = None;
    let mut portable = false;
    let mut i = 0usize;
    while i < raw.len() {
        match raw[i].as_str() {
            "--data-dir" => {
                i += 1;
                match raw.get(i) {
                    Some(v) => data_dir_override = Some(PathBuf::from(v)),
                    None => {
                        eprintln!("--data-dir requires a path\n");
                        eprintln!("{}", cli::usage());
                        std::process::exit(2);
                    }
                }
            }
            s if s.starts_with("--data-dir=") => {
                let v = &s["--data-dir=".len()..];
                if v.is_empty() {
                    eprintln!("--data-dir requires a path\n");
                    eprintln!("{}", cli::usage());
                    std::process::exit(2);
                }
                data_dir_override = Some(PathBuf::from(v));
            }
            "--portable" => portable = true,
            _ => rest.push(raw[i].clone()),
        }
        i += 1;
    }
    if portable {
        let dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("data")))
            .unwrap_or_else(|| PathBuf::from("data"));
        AppSettings::set_data_dir_override(dir);
    } else if let Some(dir) = data_dir_override {
        AppSettings::set_data_dir_override(dir);
    }

    let data_dir = AppSettings::default_data_dir();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::create_dir_all(&data_dir);
        let _ = std::fs::set_permissions(&data_dir, std::fs::Permissions::from_mode(0o700));
    }
    lv_log::init(&data_dir.join("logs"));
    lv_log::info(
        "app",
        &format!(
            "starting {} {} ({}/{})",
            cli::APP_NAME,
            cli::VERSION,
            std::env::consts::OS,
            std::env::consts::ARCH
        ),
    );

    let first = rest.first().map(String::as_str);
    let is_cli = matches!(
        first,
        Some(
            "list"
                | "search"
                | "albums"
                | "download"
                | "version"
                | "help"
                | "--help"
                | "-h"
                | "--version"
                | "-V"
        )
    );
    if is_cli {
        std::process::exit(cli::run(&rest));
    }
    if let Some(cmd) = first {
        if cmd == "gui" {
            rest.remove(0);
        } else {
            eprintln!("Unknown command or option: {cmd}\n");
            eprintln!("{}", cli::usage());
            std::process::exit(2);
        }
    }
    if let Some(extra) = rest.first() {
        eprintln!("Unexpected argument: {extra}\n");
        eprintln!("{}", cli::usage());
        std::process::exit(2);
    }

    lv_log::info("gui", "opening main window");
    application()
        .with_quit_mode(QuitMode::LastWindowClosed)
        .run(|cx| {
            let bounds = Bounds::centered(None, size(px(1280.0), px(820.0)), cx);
            cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("Google Photos Desktop Client".into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                |window, cx| cx.new(|cx| LocalViewApp::new(window, cx)),
            )
            .detach_and_log_err(cx);
            cx.activate(true);
        });
}
