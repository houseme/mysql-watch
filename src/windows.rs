use super::*;
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
define_windows_service!(entry, service_main);
pub fn serve() -> Result<()> {
    service_dispatcher::start("MySQLWatch", entry)?;
    Ok(())
}
fn service_main(_: Vec<std::ffi::OsString>) {
    let (tx, mut rx) = tokio::sync::watch::channel(false);
    let Ok(h) = service_control_handler::register("MySQLWatch", move |control| match control {
        ServiceControl::Stop | ServiceControl::Shutdown => {
            let _ = tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    }) else {
        return;
    };
    let report = |current_state, code| {
        h.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state,
            controls_accepted: if current_state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: ServiceExitCode::Win32(code),
            checkpoint: 0,
            wait_hint: Duration::ZERO,
            process_id: None,
        })
    };
    let result = (|| -> Result<()> {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        report(ServiceState::Running, 0)?;
        rt.block_on(start(Cli::parse(), async move {
            let _ = rx.changed().await;
        }))
    })();
    let _ = report(ServiceState::Stopped, if result.is_ok() { 0 } else { 1 });
}
