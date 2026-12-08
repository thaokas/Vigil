#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use vigil::app::{self, AppLaunch};
use vigil::config::{self, Config};
use vigil::metrics::mock_frame;
use vigil::metrics::sampler::SamplerHandle;
use vigil::platform::{autostart, instance, window};

#[derive(Clone, Debug, PartialEq, Eq)]
enum CliCommand {
    RunGui,
    DumpJson,
    InstallAutostart,
    UninstallAutostart,
    Help,
    Version,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CliOptions {
    command: CliCommand,
    config_path: Option<PathBuf>,
    mock: bool,
}

fn parse_args_from(args: Vec<OsString>) -> Result<CliOptions, String> {
    let mut pargs = pico_args::Arguments::from_vec(args);

    if pargs.contains(["-h", "--help"]) {
        return Ok(CliOptions {
            command: CliCommand::Help,
            config_path: None,
            mock: false,
        });
    }

    if pargs.contains(["-V", "--version"]) {
        return Ok(CliOptions {
            command: CliCommand::Version,
            config_path: None,
            mock: false,
        });
    }

    let dump_json = pargs.contains("--dump-json");
    let install_autostart = pargs.contains("--install-autostart");
    let uninstall_autostart = pargs.contains("--uninstall-autostart");
    let mock = pargs.contains("--mock");
    let config_path: Option<PathBuf> = pargs
        .opt_value_from_os_str("--config", |s| {
            Ok::<PathBuf, &'static str>(PathBuf::from(s))
        })
        .map_err(|e| format!("invalid --config argument: {e}"))?;

    let remaining = pargs.finish();
    if !remaining.is_empty() {
        return Err(format!("unexpected arguments: {remaining:?}"));
    }

    let mode_count =
        usize::from(dump_json) + usize::from(install_autostart) + usize::from(uninstall_autostart);
    if mode_count > 1 {
        return Err(
            "--dump-json, --install-autostart, and --uninstall-autostart are mutually exclusive"
                .to_string(),
        );
    }

    let command = if dump_json {
        CliCommand::DumpJson
    } else if install_autostart {
        CliCommand::InstallAutostart
    } else if uninstall_autostart {
        CliCommand::UninstallAutostart
    } else {
        CliCommand::RunGui
    };

    Ok(CliOptions {
        command,
        config_path,
        mock,
    })
}

fn print_usage() {
    let _ = writeln!(
        io::stdout(),
        "VIGIL v{} - Portrait top-edge system status strip for Windows\n\
         \n\
         USAGE:\n\
           vigil.exe [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           --config <path>          Override default %APPDATA%\\Vigil\\config.toml\n\
           --mock                   Use deterministic mock metrics instead of live sampling\n\
           --dump-json              Sample one live snapshot, print JSON to stdout, and exit\n\
           --install-autostart      Register per-user startup under HKCU\\...\\Run and exit\n\
           --uninstall-autostart    Remove per-user startup entry from HKCU\\...\\Run and exit\n\
           -V, --version            Print version information\n\
           -h, --help               Print this help message",
        env!("CARGO_PKG_VERSION")
    );
    let _ = io::stdout().flush();
}

#[cfg(windows)]
fn attach_parent_console() {
    const ATTACH_PARENT_PROCESS: u32 = u32::MAX;
    const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
    const INVALID_HANDLE_VALUE: isize = -1;

    #[link(name = "kernel32")]
    extern "system" {
        fn AttachConsole(dw_process_id: u32) -> i32;
        fn GetStdHandle(n_std_handle: u32) -> isize;
    }

    // Attach to parent cmd/PowerShell console in release GUI-subsystem builds when stdout is not
    // already redirected to a pipe or file.
    // SAFETY: Standard Win32 kernel32 console APIs with constant parameters.
    unsafe {
        let out = GetStdHandle(STD_OUTPUT_HANDLE);
        if out == 0 || out == INVALID_HANDLE_VALUE {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

#[cfg(not(windows))]
fn attach_parent_console() {}

fn main() -> ExitCode {
    // 1. Enable Per-Monitor DPI v2 as early as possible before any window or monitor query.
    window::enable_per_monitor_dpi_v2();

    // 2. Parse CLI arguments via pico-args.
    let raw_args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let opts = match parse_args_from(raw_args) {
        Ok(o) => o,
        Err(msg) => {
            attach_parent_console();
            let _ = writeln!(io::stderr(), "error: {msg}\n");
            let _ = io::stderr().flush();
            print_usage();
            return ExitCode::from(2);
        }
    };

    // 3. Handle CLI subcommands without single-instance lock or GUI window.
    match opts.command {
        CliCommand::Help => {
            attach_parent_console();
            print_usage();
            return ExitCode::SUCCESS;
        }
        CliCommand::Version => {
            attach_parent_console();
            let _ = writeln!(io::stdout(), "vigil {}", env!("CARGO_PKG_VERSION"));
            let _ = io::stdout().flush();
            return ExitCode::SUCCESS;
        }
        CliCommand::InstallAutostart => {
            attach_parent_console();
            let exe = match std::env::current_exe() {
                Ok(p) => p,
                Err(err) => {
                    let _ = writeln!(io::stderr(), "error: failed to locate current exe: {err}");
                    let _ = io::stderr().flush();
                    return ExitCode::FAILURE;
                }
            };
            match autostart::install(&exe) {
                Ok(()) => {
                    let _ = writeln!(
                        io::stdout(),
                        "Installed VIGIL autostart entry for {}",
                        exe.display()
                    );
                    let _ = io::stdout().flush();
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    let _ = writeln!(io::stderr(), "error: failed to install autostart: {err}");
                    let _ = io::stderr().flush();
                    return ExitCode::FAILURE;
                }
            }
        }
        CliCommand::UninstallAutostart => {
            attach_parent_console();
            match autostart::uninstall() {
                Ok(()) => {
                    let _ = writeln!(io::stdout(), "Removed VIGIL autostart entry");
                    let _ = io::stdout().flush();
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    let _ = writeln!(io::stderr(), "error: failed to uninstall autostart: {err}");
                    let _ = io::stderr().flush();
                    return ExitCode::FAILURE;
                }
            }
        }
        CliCommand::DumpJson => {
            attach_parent_console();
            let cfg = load_cli_config(opts.config_path.as_ref());
            let frame = if opts.mock {
                mock_frame()
            } else {
                match SamplerHandle::sample_once_blocking(&cfg) {
                    Ok(f) => f,
                    Err(err) => {
                        let _ = writeln!(io::stderr(), "error: sampling failed: {err}");
                        let _ = io::stderr().flush();
                        return ExitCode::FAILURE;
                    }
                }
            };
            match serde_json::to_string_pretty(&frame.snap) {
                Ok(json) => {
                    let _ = writeln!(io::stdout(), "{json}");
                    let _ = io::stdout().flush();
                    return ExitCode::SUCCESS;
                }
                Err(err) => {
                    let _ = writeln!(io::stderr(), "error: JSON serialization failed: {err}");
                    let _ = io::stderr().flush();
                    return ExitCode::FAILURE;
                }
            }
        }
        CliCommand::RunGui => {}
    }

    // 4. Normal GUI startup strictly following PRODUCT_PLAN.md §10.4:
    //    logging -> single-instance mutex -> config load_or_create -> app::run
    if let Err(err) = config::init_logging() {
        eprintln!("[vigil] logging init warning: {err}");
    }

    let single_instance = match instance::acquire() {
        Ok(Some(guard)) => guard,
        Ok(None) => {
            log::info!("Another VIGIL instance is already running; notifying it and exiting");
            let _ = app::notify_existing_instance();
            return ExitCode::SUCCESS;
        }
        Err(err) => {
            log::error!("Failed to acquire single-instance mutex: {err}");
            return ExitCode::FAILURE;
        }
    };

    let config_path = opts.config_path.unwrap_or_else(config::default_config_path);

    let (initial_config, startup_config_error) = match config::load_or_create(&config_path) {
        Ok((cfg, err_opt)) => (cfg, err_opt),
        Err(err) => {
            log::warn!(
                "Failed to load/create config at `{}` ({err}); using defaults",
                config_path.display()
            );
            (Config::default().sanitized(), Some(err.to_string()))
        }
    };

    let launch = AppLaunch {
        config_path,
        initial_config,
        startup_config_error,
        mock_mode: opts.mock,
        single_instance,
    };

    if let Err(err) = app::run(launch) {
        log::error!("VIGIL exited with error: {err}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}

fn load_cli_config(custom_path: Option<&PathBuf>) -> Config {
    let Some(path) = custom_path else {
        return Config::default().sanitized();
    };
    match config::load_or_create(path) {
        Ok((cfg, None)) => cfg,
        Ok((cfg, Some(err_msg))) => {
            let _ = writeln!(io::stderr(), "warning: {err_msg}; using default config");
            cfg
        }
        Err(err) => {
            let _ = writeln!(
                io::stderr(),
                "warning: failed to load `{}` ({err}); using default config",
                path.display()
            );
            Config::default().sanitized()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_os(items: &[&str]) -> Vec<OsString> {
        items.iter().map(OsString::from).collect()
    }

    #[test]
    fn parse_cli_defaults_and_flags() {
        assert_eq!(
            parse_args_from(to_os(&[])),
            Ok(CliOptions {
                command: CliCommand::RunGui,
                config_path: None,
                mock: false,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--mock", "--config", r"C:\tmp\my.toml"])),
            Ok(CliOptions {
                command: CliCommand::RunGui,
                config_path: Some(PathBuf::from(r"C:\tmp\my.toml")),
                mock: true,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--dump-json"])),
            Ok(CliOptions {
                command: CliCommand::DumpJson,
                config_path: None,
                mock: false,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--dump-json", "--mock"])),
            Ok(CliOptions {
                command: CliCommand::DumpJson,
                config_path: None,
                mock: true,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--install-autostart"])),
            Ok(CliOptions {
                command: CliCommand::InstallAutostart,
                config_path: None,
                mock: false,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--uninstall-autostart"])),
            Ok(CliOptions {
                command: CliCommand::UninstallAutostart,
                config_path: None,
                mock: false,
            })
        );

        assert_eq!(
            parse_args_from(to_os(&["--help"])),
            Ok(CliOptions {
                command: CliCommand::Help,
                config_path: None,
                mock: false,
            })
        );
    }

    #[test]
    fn parse_cli_rejects_mutually_exclusive_and_unknown_args() {
        assert!(parse_args_from(to_os(&["--dump-json", "--install-autostart"])).is_err());
        assert!(parse_args_from(to_os(&["--install-autostart", "--uninstall-autostart"])).is_err());
        assert!(parse_args_from(to_os(&["--unknown-flag"])).is_err());
    }
}
