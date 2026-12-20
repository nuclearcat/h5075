mod ble;
mod chart;
mod icon_render;
mod protocol;
mod screenshots;
mod storage;
mod tray;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use adw::prelude::*;
use adw::Application;

use crate::ble::{run_ble_worker, BackendCommand, BackendEvent};
use crate::storage::load_settings;
use crate::tray::{run_tray_service, TrayState};

const APP_ID: &str = "io.github.h5075.Monitor";

struct CliArgs {
    minimized: bool,
    address: Option<String>,
    import_csv: Option<PathBuf>,
    screenshots_dir: Option<PathBuf>,
}

fn parse_args() -> Result<Option<CliArgs>, String> {
    let mut args = std::env::args().skip(1);
    let mut parsed = CliArgs {
        minimized: false,
        address: None,
        import_csv: None,
        screenshots_dir: None,
    };

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!(
                    "H5075 Monitor {}\n\
                     Elegant Ubuntu & Debian BLE tray monitor and history plotter for Govee H5075.\n\n\
                     USAGE:\n  h5075-monitor [OPTIONS]\n\n\
                     OPTIONS:\n\
                       --minimized, --tray       Start hidden in the system tray\n\
                       --address <MAC>           Preferred H5075 Bluetooth MAC address\n\
                       --import <PATH.CSV>       Pre-load an existing H5075 history CSV\n\
                       -V, --version             Print version information\n\
                       -h, --help                Print this help message",
                    env!("CARGO_PKG_VERSION")
                );
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("h5075-monitor {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--minimized" | "--tray" => parsed.minimized = true,
            "--address" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing MAC address after --address".to_string())?;
                parsed.address = Some(val.to_uppercase());
            }
            "--import" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing CSV path after --import".to_string())?;
                parsed.import_csv = Some(PathBuf::from(val));
            }
            "--generate-screenshots" => {
                let val = args
                    .next()
                    .ok_or_else(|| "Missing directory path after --generate-screenshots".to_string())?;
                parsed.screenshots_dir = Some(PathBuf::from(val));
            }
            other => return Err(format!("Unknown argument: {other}")),
        }
    }

    Ok(Some(parsed))
}

fn main() -> ExitCode {
    let cli = match parse_args() {
        Ok(Some(c)) => c,
        Ok(None) => return ExitCode::SUCCESS,
        Err(msg) => {
            eprintln!("Error: {msg}\nRun with --help for usage.");
            return ExitCode::FAILURE;
        }
    };

    let mut settings = load_settings();
    if let Some(ref addr) = cli.address {
        settings.preferred_address = Some(addr.clone());
    }

    let (event_tx, event_rx) = async_channel::bounded::<BackendEvent>(256);
    let (ble_cmd_tx, ble_cmd_rx) = async_channel::bounded::<BackendCommand>(32);
    let (tray_update_tx, tray_update_rx) = async_channel::bounded::<TrayState>(64);

    let initial_tray = TrayState {
        temp_unit: settings.temp_unit,
        tray_mode: settings.tray_mode,
        ..Default::default()
    };

    let screenshot_mode = cli.screenshots_dir.is_some();
    let import_csv = cli.import_csv.or_else(|| {
        if screenshot_mode {
            Some(
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/sample_1531pt.csv"),
            )
        } else {
            None
        }
    });

    // Dedicated multi-threaded Tokio runtime for BlueZ D-Bus & StatusNotifierItem
    // (skipped during deterministic headless screenshot generation).
    if !screenshot_mode {
        let preferred_addr = settings.preferred_address.clone();
        let event_tx_ble = event_tx.clone();
        let event_tx_tray = event_tx;
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(async move {
                let ble_task =
                    tokio::spawn(run_ble_worker(event_tx_ble, ble_cmd_rx, preferred_addr));
                let tray_task = tokio::spawn(run_tray_service(
                    initial_tray,
                    tray_update_rx,
                    event_tx_tray,
                ));
                let _ = tokio::join!(ble_task, tray_task);
            });
        });
    } else {
        drop(event_tx);
        drop(ble_cmd_rx);
        drop(tray_update_rx);
    }

    let app = Application::builder().application_id(APP_ID).build();

    let controller_slot: std::rc::Rc<std::cell::RefCell<Option<ui::GuiController>>> =
        std::rc::Rc::new(std::cell::RefCell::new(None));
    let settings_slot = std::rc::Rc::new(std::cell::RefCell::new(Some(settings)));
    let import_slot = std::rc::Rc::new(std::cell::RefCell::new(import_csv));
    let shots_slot = std::rc::Rc::new(std::cell::RefCell::new(cli.screenshots_dir));
    let minimized = cli.minimized && !screenshot_mode;

    {
        let controller_slot = controller_slot.clone();
        let settings_slot = settings_slot.clone();
        let import_slot = import_slot.clone();
        let shots_slot = shots_slot.clone();
        let ble_cmd_tx = ble_cmd_tx.clone();
        let tray_update_tx = tray_update_tx.clone();
        app.connect_activate(move |app| {
            if let Some(existing) = controller_slot.borrow().as_ref() {
                existing.present_main_window();
                return;
            }
            let settings = settings_slot.borrow_mut().take().unwrap_or_default();
            let import_path = import_slot.borrow_mut().take();
            let ctrl = ui::build_gui(
                app,
                settings,
                import_path,
                minimized,
                ble_cmd_tx.clone(),
                event_rx.clone(),
                tray_update_tx.clone(),
            );
            *controller_slot.borrow_mut() = Some(ctrl.clone());
            if let Some(out_dir) = shots_slot.borrow_mut().take() {
                screenshots::run_screenshot_sequence(ctrl, out_dir);
            }
        });
    }

    // Pass empty argv to GTK because we already parsed our own CLI flags.
    let code = app.run_with_args::<&str>(&[]);
    if code == gtk4::glib::ExitCode::SUCCESS {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
