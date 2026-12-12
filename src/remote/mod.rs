pub mod ftp;
pub mod sftp;

use crate::models::{
    join_remote, remote_file_name, FileEntry, Protocol, RemoteCmd, Site, TransferDir, UiEvent,
};
use anyhow::Result;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use tokio::sync::mpsc as tmpsc;

pub enum Backend {
    Ssh(sftp::SshClient),
    Ftp(ftp::FtpClient),
}

impl Backend {
    async fn connect(site: &Site) -> Result<(Self, String)> {
        match site.protocol {
            Protocol::Sftp | Protocol::Scp => {
                let (c, cwd) = sftp::SshClient::connect(site).await?;
                Ok((Backend::Ssh(c), cwd))
            }
            Protocol::Ftp | Protocol::Ftps => {
                let (c, cwd) = ftp::FtpClient::connect(site).await?;
                Ok((Backend::Ftp(c), cwd))
            }
        }
    }

    async fn list(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        match self {
            Backend::Ssh(c) => c.list(path).await,
            Backend::Ftp(c) => c.list(path).await,
        }
    }

    async fn upload_file(
        &mut self,
        local: &Path,
        remote: &str,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.upload_file(local, remote, progress).await,
            Backend::Ftp(c) => c.upload_file(local, remote, progress).await,
        }
    }

    async fn download_file(
        &mut self,
        remote: &str,
        local: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.download_file(remote, local, progress).await,
            Backend::Ftp(c) => c.download_file(remote, local, progress).await,
        }
    }

    async fn mkdir(&mut self, path: &str) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.mkdir(path).await,
            Backend::Ftp(c) => c.mkdir(path).await,
        }
    }

    async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.rename(from, to).await,
            Backend::Ftp(c) => c.rename(from, to).await,
        }
    }

    async fn delete_file(&mut self, path: &str) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.delete_file(path).await,
            Backend::Ftp(c) => c.delete_file(path).await,
        }
    }

    async fn delete_dir(&mut self, path: &str) -> Result<()> {
        let entries = self.list(path).await?;
        for e in entries {
            let child = join_remote(path, &e.name);
            if e.is_dir {
                Box::pin(self.delete_dir(&child)).await?;
            } else {
                self.delete_file(&child).await?;
            }
        }
        match self {
            Backend::Ssh(c) => c.rmdir(path).await,
            Backend::Ftp(c) => c.rmdir(path).await,
        }
    }

    async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        match self {
            Backend::Ssh(c) => c.chmod(path, mode).await,
            Backend::Ftp(c) => c.chmod(path, mode).await,
        }
    }

    async fn disconnect(self) {
        match self {
            Backend::Ssh(c) => c.disconnect().await,
            Backend::Ftp(c) => c.disconnect().await,
        }
    }
}

async fn upload_recursive(
    backend: &mut Backend,
    local: &Path,
    remote_dir: &str,
    transfer_id: u64,
    tx: &Sender<UiEvent>,
) -> Result<()> {
    let name = local
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let target = join_remote(remote_dir, &name);
    if local.is_dir() {
        let _ = backend.mkdir(&target).await;
        let mut rd = tokio::fs::read_dir(local).await?;
        while let Some(entry) = rd.next_entry().await? {
            let child = entry.path();
            Box::pin(upload_recursive(backend, &child, &target, transfer_id, tx)).await?;
        }
    } else {
        let label = name.clone();
        let tx_c = tx.clone();
        backend
            .upload_file(local, &target, &|done, total| {
                let _ = tx_c.send(UiEvent::TransferProgress {
                    id: transfer_id,
                    label: label.clone(),
                    direction: TransferDir::Upload,
                    done,
                    total,
                });
            })
            .await?;
    }
    Ok(())
}

async fn download_recursive(
    backend: &mut Backend,
    remote_path: &str,
    is_dir: bool,
    local_dir: &Path,
    transfer_id: u64,
    tx: &Sender<UiEvent>,
) -> Result<()> {
    let name = remote_file_name(remote_path).to_string();
    let target = local_dir.join(&name);
    if is_dir {
        tokio::fs::create_dir_all(&target).await?;
        let entries = backend.list(remote_path).await?;
        for e in entries {
            let child_remote = join_remote(remote_path, &e.name);
            Box::pin(download_recursive(
                backend,
                &child_remote,
                e.is_dir,
                &target,
                transfer_id,
                tx,
            ))
            .await?;
        }
    } else {
        let label = name.clone();
        let tx_c = tx.clone();
        backend
            .download_file(remote_path, &target, &|done, total| {
                let _ = tx_c.send(UiEvent::TransferProgress {
                    id: transfer_id,
                    label: label.clone(),
                    direction: TransferDir::Download,
                    done,
                    total,
                });
            })
            .await?;
    }
    Ok(())
}

fn is_session_expired(err: &anyhow::Error) -> bool {
    let s = format!("{err:#}").to_lowercase();
    [
        "eof",
        "broken pipe",
        "connection reset",
        "connection aborted",
        "closed",
        "disconnect",
        "channel",
        "not connected",
        "timed out",
        "timeout",
        "inactivity",
        "send error",
    ]
    .iter()
    .any(|k| s.contains(k))
}

pub fn spawn_worker(cmd_rx: Receiver<RemoteCmd>, ev_tx: Sender<UiEvent>, ctx: eframe::egui::Context) {
    let (async_tx, mut async_rx) = tmpsc::unbounded_channel::<RemoteCmd>();

    std::thread::spawn(move || {
        while let Ok(cmd) = cmd_rx.recv() {
            if async_tx.send(cmd).is_err() {
                break;
            }
        }
    });

    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("tokio runtime");

        let send_tx = ev_tx.clone();
        let send_ctx = ctx.clone();
        let send = move |ev: UiEvent| {
            let _ = send_tx.send(ev);
            send_ctx.request_repaint();
        };

        rt.block_on(async move {
            let mut backend: Option<Backend> = None;

            while let Some(cmd) = async_rx.recv().await {
                match cmd {
                    RemoteCmd::Connect(site) => {
                        if let Some(old) = backend.take() {
                            old.disconnect().await;
                        }
                        let label = if site.name.trim().is_empty() {
                            format!(
                                "{}://{}@{}:{}",
                                site.protocol.label().to_lowercase(),
                                site.username,
                                site.host,
                                site.port
                            )
                        } else {
                            site.name.clone()
                        };
                        match Backend::connect(&site).await {
                            Ok((b, cwd)) => {
                                let start_dir = if site.remote_path.trim().is_empty() {
                                    cwd
                                } else {
                                    site.remote_path.trim().to_string()
                                };
                                backend = Some(b);
                                send(UiEvent::Connected {
                                    label,
                                    cwd: start_dir.clone(),
                                });
                                if let Some(b) = backend.as_mut() {
                                    match b.list(&start_dir).await {
                                        Ok(entries) => {
                                            send(UiEvent::Listed {
                                                path: start_dir,
                                                entries,
                                            });
                                        }
                                        Err(e) => {
                                            send(UiEvent::Error(format!(
                                                "List failed: {e}"
                                            )));
                                        }
                                    }
                                }
                            }
                            Err(e) => {
                                send(UiEvent::Error(format!("Connect failed: {e}")));
                            }
                        }
                    }
                    RemoteCmd::Disconnect => {
                        if let Some(old) = backend.take() {
                            old.disconnect().await;
                        }
                        send(UiEvent::Disconnected);
                    }
                    RemoteCmd::List(path) => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match b.list(&path).await {
                            Ok(entries) => {
                                send(UiEvent::Listed { path, entries });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                } else {
                                    send(UiEvent::Error(format!("List failed: {e}")));
                                }
                            }
                        }
                    }
                    RemoteCmd::Upload {
                        local,
                        remote_dir,
                        transfer_id,
                    } => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match upload_recursive(b, &local, &remote_dir, transfer_id, &ev_tx).await {
                            Ok(()) => {
                                send(UiEvent::TransferDone {
                                    id: transfer_id,
                                    refresh_remote: true,
                                    refresh_local: false,
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                }
                                send(UiEvent::TransferError {
                                    id: transfer_id,
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                    RemoteCmd::UploadFileExact {
                        local,
                        remote_path,
                        transfer_id,
                    } => {
                        let Some(b) = backend.as_mut() else { continue };
                        let label = remote_file_name(&remote_path).to_string();
                        let tx_c = ev_tx.clone();
                        let ctx_c = ctx.clone();
                        match b
                            .upload_file(&local, &remote_path, &|done, total| {
                                let _ = tx_c.send(UiEvent::TransferProgress {
                                    id: transfer_id,
                                    label: label.clone(),
                                    direction: TransferDir::Upload,
                                    done,
                                    total,
                                });
                                ctx_c.request_repaint();
                            })
                            .await
                        {
                            Ok(()) => {
                                send(UiEvent::TransferDone {
                                    id: transfer_id,
                                    refresh_remote: true,
                                    refresh_local: false,
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                }
                                send(UiEvent::TransferError {
                                    id: transfer_id,
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                    RemoteCmd::Download {
                        remote_path,
                        is_dir,
                        local_dir,
                        transfer_id,
                    } => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match download_recursive(
                            b,
                            &remote_path,
                            is_dir,
                            &local_dir,
                            transfer_id,
                            &ev_tx,
                        )
                        .await
                        {
                            Ok(()) => {
                                send(UiEvent::TransferDone {
                                    id: transfer_id,
                                    refresh_remote: false,
                                    refresh_local: true,
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                }
                                send(UiEvent::TransferError {
                                    id: transfer_id,
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                    RemoteCmd::DownloadToExact {
                        remote_path,
                        local_path,
                        open_after,
                        transfer_id,
                    } => {
                        let Some(b) = backend.as_mut() else { continue };
                        let label = remote_file_name(&remote_path).to_string();
                        let tx_c = ev_tx.clone();
                        let ctx_c = ctx.clone();
                        match b
                            .download_file(&remote_path, &local_path, &|done, total| {
                                let _ = tx_c.send(UiEvent::TransferProgress {
                                    id: transfer_id,
                                    label: label.clone(),
                                    direction: TransferDir::Download,
                                    done,
                                    total,
                                });
                                ctx_c.request_repaint();
                            })
                            .await
                        {
                            Ok(()) => {
                                send(UiEvent::TransferDone {
                                    id: transfer_id,
                                    refresh_remote: false,
                                    refresh_local: false,
                                });
                                if open_after {
                                    send(UiEvent::EditReady {
                                        local_path,
                                        remote_path,
                                    });
                                }
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                }
                                send(UiEvent::TransferError {
                                    id: transfer_id,
                                    error: e.to_string(),
                                });
                            }
                        }
                    }
                    RemoteCmd::Mkdir(path) => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match b.mkdir(&path).await {
                            Ok(()) => {
                                send(UiEvent::OpDone {
                                    refresh_remote: true,
                                    message: format!("Created {path}"),
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                } else {
                                    send(UiEvent::Error(format!("Mkdir failed: {e}")));
                                }
                            }
                        }
                    }
                    RemoteCmd::Rename { from, to } => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match b.rename(&from, &to).await {
                            Ok(()) => {
                                send(UiEvent::OpDone {
                                    refresh_remote: true,
                                    message: format!("Moved to {to}"),
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                } else {
                                    send(UiEvent::Error(format!("Rename failed: {e}")));
                                }
                            }
                        }
                    }
                    RemoteCmd::Delete { path, is_dir } => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        let res = if is_dir {
                            b.delete_dir(&path).await
                        } else {
                            b.delete_file(&path).await
                        };
                        match res {
                            Ok(()) => {
                                send(UiEvent::OpDone {
                                    refresh_remote: true,
                                    message: format!("Deleted {path}"),
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                } else {
                                    send(UiEvent::Error(format!("Delete failed: {e}")));
                                }
                            }
                        }
                    }
                    RemoteCmd::Chmod { path, mode } => {
                        let Some(b) = backend.as_mut() else {
                            send(UiEvent::SessionExpired("Session closed".to_string()));
                            continue;
                        };
                        match b.chmod(&path, mode).await {
                            Ok(()) => {
                                send(UiEvent::OpDone {
                                    refresh_remote: true,
                                    message: format!("chmod {:o} {path}", mode),
                                });
                            }
                            Err(e) => {
                                if is_session_expired(&e) {
                                    backend = None;
                                    send(UiEvent::SessionExpired(e.to_string()));
                                } else {
                                    send(UiEvent::Error(format!("chmod failed: {e}")));
                                }
                            }
                        }
                    }
                }
            }
        });
    });
}
