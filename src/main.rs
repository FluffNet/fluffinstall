//! Starts the Qt application and loads the installer interface.

mod backend;
mod installer;
mod single_instance;

use cxx_qt_lib::{QGuiApplication, QQmlApplicationEngine, QQuickStyle, QUrl};
use std::ffi::{c_char, c_int, c_void};
use std::pin::Pin;
use std::process::{Child, Command, Stdio};

unsafe extern "C" {
    fn new_fluffinstall_application(
        argc: *mut c_int,
        argv: *mut *mut c_char,
    ) -> *mut QGuiApplication;
    fn set_fluffinstall_window_icon();
    fn configure_fluffinstall_qml_context(engine: *mut c_void);
}

struct SleepInhibitor {
    _process: Child,
}

fn inhibit_sleep() -> Option<SleepInhibitor> {
    match Command::new("/usr/bin/systemd-inhibit")
        .args([
            "--what=sleep",
            "--who=fluffinstall",
            "--why=FluffInstall is open",
            "--mode=block",
            "/usr/bin/cat",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(process) => Some(SleepInhibitor { _process: process }),
        Err(error) => {
            eprintln!("Could not prevent sleep while FluffInstall is open: {error}");
            None
        }
    }
}

fn main() {
    let _instance_guard = match single_instance::claim_or_notify() {
        Ok(Some(guard)) => guard,
        Ok(None) => return,
        Err(error) => {
            eprintln!("Could not enable single-instance mode: {error}");
            return;
        }
    };

    // The child command reads from a pipe owned by this process. Closing the
    // application closes the pipe and releases the systemd sleep inhibitor.
    let _sleep_inhibitor = inhibit_sleep();
    // Qt can modify argc and argv and requires both to outlive the application.
    let mut args: Vec<_> = std::env::args_os()
        .map(|arg| {
            let mut bytes = arg.into_encoded_bytes();
            bytes.push(0);
            bytes
        })
        .collect();
    let mut argc = args.len() as c_int;
    let mut argv: Vec<_> = args.iter_mut().map(|arg| arg.as_mut_ptr().cast()).collect();
    argv.push(std::ptr::null_mut());
    // The bridge transfers ownership of a QApplication with a virtual destructor.
    let mut app = unsafe {
        cxx::UniquePtr::from_raw(new_fluffinstall_application(&mut argc, argv.as_mut_ptr()))
    };
    let mut engine = QQmlApplicationEngine::new();

    // KWin uses this name to match the window with fluffinstall.desktop and
    // show the Fluff Linux icon in the task manager.
    QGuiApplication::set_desktop_file_name(&"fluffinstall".into());
    unsafe {
        set_fluffinstall_window_icon();
    }
    QQuickStyle::set_style(&"Fusion".into());

    if let Some(mut engine) = engine.as_mut() {
        unsafe {
            configure_fluffinstall_qml_context(Pin::get_unchecked_mut(engine.as_mut())
                as *mut QQmlApplicationEngine
                as *mut c_void);
        }
        engine.load(&QUrl::from(
            "qrc:/qt/qml/org/flufflinux/installer/qml/Main.qml",
        ));
    }

    if let Some(app) = app.as_mut() {
        app.exec();
    }
}
