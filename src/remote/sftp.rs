use crate::models::{remote_file_name, FileEntry, Protocol, Site};
use anyhow::{bail, Context, Result};
use russh::client::{self, Handle, Handler};
use russh::keys::{load_secret_key, PrivateKeyWithHashAlg};
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::FileAttributes;
use std::path::Path;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct NoCheckHandler;

impl Handler for NoCheckHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        _server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

pub struct SshClient {
    session: Handle<NoCheckHandler>,
    sftp: SftpSession,
    use_scp: bool,
}

impl SshClient {
    pub async fn connect(site: &Site) -> Result<(Self, String)> {
        let config = Arc::new(client::Config {
            inactivity_timeout: Some(std::time::Duration::from_secs(600)),
            keepalive_interval: Some(std::time::Duration::from_secs(30)),
            ..Default::default()
        });
        let addr = (site.host.as_str(), site.port);
        let mut session = client::connect(config, addr, NoCheckHandler)
            .await
            .context("SSH connect failed")?;

        let mut authed = false;
        let key_path = site.key_path.trim();
        if !key_path.is_empty() {
            let pass = if site.key_passphrase.is_empty() {
                None
            } else {
                Some(site.key_passphrase.as_str())
            };
            let key = load_secret_key(key_path, pass).context("Failed to load SSH private key")?;
            let hash_alg = session
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten();
            let res = session
                .authenticate_publickey(&site.username, PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg))
                .await
                .context("Public key auth failed")?;
            authed = res.success();
        }

        let mut last_methods = String::new();
        if !authed && !site.password.is_empty() {
            let res = session
                .authenticate_password(&site.username, &site.password)
                .await
                .context("Password auth failed")?;
            authed = res.success();
            if !authed {
                if let client::AuthResult::Failure { remaining_methods, .. } = res {
                    last_methods = format!("{remaining_methods:?}");
                }
            }
        }

        if !authed && !site.password.is_empty() {
            if let Ok(mut kbd) = session
                .authenticate_keyboard_interactive_start(&site.username, None)
                .await
            {
                for _ in 0..4 {
                    match kbd {
                        client::KeyboardInteractiveAuthResponse::Success => {
                            authed = true;
                            break;
                        }
                        client::KeyboardInteractiveAuthResponse::InfoRequest { prompts, .. } => {
                            let answers = prompts
                                .iter()
                                .map(|_| site.password.clone())
                                .collect::<Vec<_>>();
                            match session
                                .authenticate_keyboard_interactive_respond(answers)
                                .await
                            {
                                Ok(next) => kbd = next,
                                Err(_) => break,
                            }
                        }
                        client::KeyboardInteractiveAuthResponse::Failure {
                            remaining_methods, ..
                        } => {
                            last_methods = format!("{remaining_methods:?}");
                            break;
                        }
                    }
                }
            }
        }

        if !authed {
            if last_methods.is_empty() {
                bail!("SSH authentication rejected (check user/password/port)");
            } else {
                bail!("SSH authentication rejected (server allows: {last_methods})");
            }
        }

        let channel = session
            .channel_open_session()
            .await
            .context("Failed to open SSH channel")?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .context("Failed to start SFTP subsystem")?;
        let sftp = SftpSession::new(channel.into_stream())
            .await
            .context("Failed to init SFTP session")?;

        let cwd = sftp
            .canonicalize(".")
            .await
            .map(|s| s.to_string())
            .unwrap_or_else(|_| "/".to_string());

        Ok((
            Self {
                session,
                sftp,
                use_scp: site.protocol == Protocol::Scp,
            },
            cwd,
        ))
    }

    pub async fn list(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        let rd = self.sftp.read_dir(path).await.context("read_dir failed")?;
        let mut entries = Vec::new();
        for item in rd {
            let name = item.file_name();
            if name == "." || name == ".." {
                continue;
            }
            let meta = item.metadata();
            let is_dir = item.file_type().is_dir();
            entries.push(FileEntry {
                name,
                is_dir,
                size: meta.size.unwrap_or(0),
                modified: meta.mtime.map(|m| m as i64),
                mode: meta.permissions,
            });
        }
        entries.sort_by(|a, b| {
            b.is_dir
                .cmp(&a.is_dir)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        Ok(entries)
    }

    pub async fn upload_file(
        &mut self,
        local: &Path,
        remote: &str,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        if self.use_scp {
            return self.scp_upload(local, remote, progress).await;
        }
        let mut lfile = tokio::fs::File::open(local).await?;
        let total = lfile.metadata().await?.len();
        let mut rfile = self.sftp.create(remote).await.context("SFTP create failed")?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, total);
        loop {
            let n = lfile.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            rfile.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(done, total);
        }
        rfile.flush().await?;
        rfile.shutdown().await?;
        Ok(())
    }

    pub async fn download_file(
        &mut self,
        remote: &str,
        local: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        if self.use_scp {
            return self.scp_download(remote, local, progress).await;
        }
        let meta = self.sftp.metadata(remote).await.ok();
        let total = meta.and_then(|m| m.size).unwrap_or(0);
        let mut rfile = self.sftp.open(remote).await.context("SFTP open failed")?;
        if let Some(parent) = local.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut lfile = tokio::fs::File::create(local).await?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, total);
        loop {
            let n = rfile.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            lfile.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(done, total);
        }
        lfile.flush().await?;
        Ok(())
    }

    async fn scp_upload(
        &mut self,
        local: &Path,
        remote: &str,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let mut lfile = tokio::fs::File::open(local).await?;
        let total = lfile.metadata().await?.len();
        let name = remote_file_name(remote);
        let escaped = shell_quote(remote);

        let channel = self
            .session
            .channel_open_session()
            .await
            .context("Failed to open SCP channel")?;
        channel
            .exec(true, format!("scp -t {escaped}"))
            .await
            .context("Failed to exec scp -t")?;

        let mut stream = channel.into_stream();
        scp_wait_ack(&mut stream).await?;

        let header = format!("C0644 {total} {name}\n");
        stream.write_all(header.as_bytes()).await?;
        stream.flush().await?;
        scp_wait_ack(&mut stream).await?;

        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, total);
        loop {
            let n = lfile.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            stream.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(done, total);
        }
        stream.write_all(&[0u8]).await?;
        stream.flush().await?;
        scp_wait_ack(&mut stream).await?;
        let _ = stream.shutdown().await;
        Ok(())
    }

    async fn scp_download(
        &mut self,
        remote: &str,
        local: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let escaped = shell_quote(remote);
        let channel = self
            .session
            .channel_open_session()
            .await
            .context("Failed to open SCP channel")?;
        channel
            .exec(true, format!("scp -f {escaped}"))
            .await
            .context("Failed to exec scp -f")?;

        let mut stream = channel.into_stream();
        stream.write_all(&[0u8]).await?;
        stream.flush().await?;

        let mut line = Vec::new();
        loop {
            let mut b = [0u8; 1];
            let n = stream.read(&mut b).await?;
            if n == 0 {
                bail!("Unexpected EOF from scp -f");
            }
            if b[0] == b'\n' {
                break;
            }
            line.push(b[0]);
        }
        let header = String::from_utf8_lossy(&line);
        if !header.starts_with('C') {
            bail!("Unexpected SCP response: {header}");
        }
        let parts: Vec<&str> = header.splitn(3, ' ').collect();
        if parts.len() < 3 {
            bail!("Malformed SCP header: {header}");
        }
        let total: u64 = parts[1].parse().context("Invalid SCP file size")?;

        stream.write_all(&[0u8]).await?;
        stream.flush().await?;

        if let Some(parent) = local.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut lfile = tokio::fs::File::create(local).await?;
        let mut remaining = total;
        let mut done = 0u64;
        let mut buf = vec![0u8; 64 * 1024];
        progress(0, total);
        while remaining > 0 {
            let want = remaining.min(buf.len() as u64) as usize;
            let n = stream.read(&mut buf[..want]).await?;
            if n == 0 {
                bail!("Unexpected EOF during SCP download");
            }
            lfile.write_all(&buf[..n]).await?;
            remaining -= n as u64;
            done += n as u64;
            progress(done, total);
        }
        lfile.flush().await?;

        let mut trailer = [0u8; 1];
        let _ = stream.read_exact(&mut trailer).await;
        stream.write_all(&[0u8]).await?;
        stream.flush().await?;
        let _ = stream.shutdown().await;
        Ok(())
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.sftp.create_dir(path).await.context("create_dir failed")?;
        Ok(())
    }

    pub async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.sftp.rename(from, to).await.context("rename failed")?;
        Ok(())
    }

    pub async fn delete_file(&mut self, path: &str) -> Result<()> {
        self.sftp.remove_file(path).await.context("remove_file failed")?;
        Ok(())
    }

    pub async fn rmdir(&mut self, path: &str) -> Result<()> {
        self.sftp.remove_dir(path).await.context("remove_dir failed")?;
        Ok(())
    }

    pub async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let mut attrs = FileAttributes::empty();
        attrs.permissions = Some(mode);
        self.sftp
            .set_metadata(path, attrs)
            .await
            .context("set_metadata failed")?;
        Ok(())
    }

    pub async fn disconnect(self) {
        let _ = self.sftp.close().await;
        let _ = self
            .session
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
    }
}

async fn scp_wait_ack<S: AsyncReadExt + Unpin>(stream: &mut S) -> Result<()> {
    let mut b = [0u8; 1];
    stream.read_exact(&mut b).await.context("SCP ack read failed")?;
    match b[0] {
        0 => Ok(()),
        1 | 2 => {
            let mut msg = Vec::new();
            loop {
                let mut ch = [0u8; 1];
                if stream.read(&mut ch).await.unwrap_or(0) == 0 || ch[0] == b'\n' {
                    break;
                }
                msg.push(ch[0]);
            }
            bail!("SCP error: {}", String::from_utf8_lossy(&msg))
        }
        other => bail!("Unexpected SCP ack byte: {other}"),
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}
