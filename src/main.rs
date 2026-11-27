mod control;
mod hardware;
mod service;

use std::error::Error;
use std::ffi::OsStr;
use std::fs;
use std::os::linux::net::SocketAddrExt;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixDatagram};
use std::time::Duration;
use tokio::net::UnixListener;
use tokio::signal::unix::{SignalKind, signal};
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;

use crate::control::Control;
use crate::device_service::v1::device_service_server::DeviceServiceServer;
use crate::hardware::{Ec, RUNTIME, SOCKET, fan_rpms};
use crate::service::Fans;

pub mod models {
    pub mod v1 {
        tonic::include_proto!("coolercontrol.models.v1");
    }
}
pub mod device_service {
    pub mod v1 {
        tonic::include_proto!("coolercontrol.device_service.v1");
    }
}

fn notify_systemd(message: &[u8]) -> std::io::Result<()> {
    let Some(path) = std::env::var_os("NOTIFY_SOCKET") else {
        return Ok(());
    };
    let address = match path.as_bytes().strip_prefix(b"@") {
        Some(name) => SocketAddr::from_abstract_name(name)?,
        None => SocketAddr::from_pathname(OsStr::new(&path))?,
    };
    UnixDatagram::unbound()?.send_to_addr(message, &address)?;
    Ok(())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn Error>> {
    let recovery_only = match std::env::args().skip(1).collect::<Vec<_>>().as_slice() {
        [] => false,
        [arg] if arg == "recover" => true,
        _ => return Err("usage: ux6404vi-fans [recover]".into()),
    };
    if recovery_only && !Ec::recovery_pending()? {
        return Ok(());
    }
    let metadata = fs::metadata(RUNTIME)?;
    if !metadata.is_dir() || metadata.uid() != 0 || metadata.permissions().mode() & 0o777 != 0o700 {
        return Err("the runtime directory must belong to root and have mode 0700".into());
    }
    let lock = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(format!("{RUNTIME}/lock"))?;
    lock.try_lock()?;
    let pending = Ec::recovery_pending()?;
    let mut control = Control::new(Ec::open()?, pending);
    if pending {
        control.reset_all()?;
        eprintln!("Recovered automatic control from the previous service instance");
    }
    if recovery_only {
        return Ok(());
    }
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    match fs::remove_file(SOCKET) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let listener = UnixListener::bind(SOCKET)?;
    fs::set_permissions(SOCKET, fs::Permissions::from_mode(0o600))?;
    let fans = Fans::new(control, fan_rpms);
    notify_systemd(b"READY=1")?;
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let server = Server::builder()
        .add_service(DeviceServiceServer::new(fans.clone()))
        .serve_with_incoming(UnixListenerStream::new(listener));
    tokio::pin!(server);
    let result = loop {
        tokio::select! {
            result = &mut server => break result,
            _ = term.recv() => break Ok(()),
            _ = interrupt.recv() => break Ok(()),
            _ = tick.tick() => {
                fans.check_health();
                if let Err(error) = notify_systemd(b"WATCHDOG=1") {
                    eprintln!("Cannot notify systemd watchdog: {error}");
                }
            }
        }
    };
    fans.release()?;
    result?;
    Ok(())
}
