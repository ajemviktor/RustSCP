use crate::models::{FileEntry, Protocol, Site};
use anyhow::{Context, Result};
use std::path::Path;
use suppaftp::tokio::{AsyncNativeTlsConnector, AsyncNativeTlsFtpStream};
use suppaftp::types::FileType;
use suppaftp::Mode;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

pub struct FtpClient {
    stream: AsyncNativeTlsFtpStream,
}

impl FtpClient {
    pub async fn connect(site: &Site) -> Result<(Self, String)> {
        let addr = format!("{}:{}", site.host, site.port);
        let mut stream = if site.protocol == Protocol::Ftps {
            let tls = suppaftp::async_native_tls::TlsConnector::new()
                .danger_accept_invalid_certs(true)
                .danger_accept_invalid_hostnames(true);
            let connector = AsyncNativeTlsConnector::from(tls);
            let s = AsyncNativeTlsFtpStream::connect(&addr)
                .await
                .context("FTPS connect failed")?;
            s.into_secure(connector, &site.host)
                .await
                .context("FTPS TLS handshake failed")?
        } else {
            AsyncNativeTlsFtpStream::connect(&addr)
                .await
                .context("FTP connect failed")?
        };

        let user = if site.username.is_empty() {
            "anonymous"
        } else {
            site.username.as_str()
        };
        let pass = if site.username.is_empty() && site.password.is_empty() {
            "anonymous@"
        } else {
            site.password.as_str()
        };
        stream.login(user, pass).await.context("FTP login failed")?;
        stream.transfer_type(FileType::Binary).await?;
        stream.set_mode(Mode::Passive);
        let cwd = stream.pwd().await.unwrap_or_else(|_| "/".to_string());
        Ok((Self { stream }, cwd))
    }

    pub async fn list(&mut self, path: &str) -> Result<Vec<FileEntry>> {
        let lines = self.stream.list(Some(path)).await.context("FTP LIST failed")?;
        let mut entries = Vec::new();
        for line in lines {
            if let Some(e) = parse_ftp_line(&line) {
                if e.name != "." && e.name != ".." {
                    entries.push(e);
                }
            }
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
        let mut lfile = tokio::fs::File::open(local).await?;
        let total = lfile.metadata().await?.len();
        let mut data = self
            .stream
            .put_with_stream(remote)
            .await
            .context("FTP STOR failed")?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, total);
        loop {
            let n = lfile.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            data.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(done, total);
        }
        data.finish().await?;
        Ok(())
    }

    pub async fn download_file(
        &mut self,
        remote: &str,
        local: &Path,
        progress: &dyn Fn(u64, u64),
    ) -> Result<()> {
        let total = self.stream.size(remote).await.unwrap_or(0) as u64;
        let mut data = self
            .stream
            .retr_as_stream(remote)
            .await
            .context("FTP RETR failed")?;
        if let Some(parent) = local.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        let mut lfile = tokio::fs::File::create(local).await?;
        let mut buf = vec![0u8; 64 * 1024];
        let mut done = 0u64;
        progress(0, total);
        loop {
            let n = data.read(&mut buf).await?;
            if n == 0 {
                break;
            }
            lfile.write_all(&buf[..n]).await?;
            done += n as u64;
            progress(done, total);
        }
        lfile.flush().await?;
        data.finish().await?;
        Ok(())
    }

    pub async fn mkdir(&mut self, path: &str) -> Result<()> {
        self.stream.mkdir(path).await.context("FTP MKD failed")?;
        Ok(())
    }

    pub async fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        self.stream
            .rename(from, to)
            .await
            .context("FTP RNFR/RNTO failed")?;
        Ok(())
    }

    pub async fn delete_file(&mut self, path: &str) -> Result<()> {
        self.stream.rm(path).await.context("FTP DELE failed")?;
        Ok(())
    }

    pub async fn rmdir(&mut self, path: &str) -> Result<()> {
        self.stream.rmdir(path).await.context("FTP RMD failed")?;
        Ok(())
    }

    pub async fn chmod(&mut self, path: &str, mode: u32) -> Result<()> {
        let cmd = format!("CHMOD {:o} {}", mode & 0o7777, path);
        self.stream.site(&cmd).await.context("FTP SITE CHMOD failed")?;
        Ok(())
    }

    pub async fn disconnect(mut self) {
        let _ = self.stream.quit().await;
    }
}

fn parse_ftp_line(line: &str) -> Option<FileEntry> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return None;
    }
    let parts: Vec<&str> = trimmed.splitn(9, ' ').filter(|s| !s.is_empty()).collect();
    if parts.len() >= 9 {
        let perm = parts[0];
        let is_dir = perm.starts_with('d');
        let size = parts[4].parse::<u64>().unwrap_or(0);
        let name = parts[8..].join(" ");
        return Some(FileEntry {
            name,
            is_dir,
            size,
            modified: None,
            mode: parse_unix_perm(perm),
        });
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    if tokens.len() >= 9 {
        let perm = tokens[0];
        let is_dir = perm.starts_with('d');
        let size = tokens[4].parse::<u64>().unwrap_or(0);
        let name = tokens[8..].join(" ");
        return Some(FileEntry {
            name,
            is_dir,
            size,
            modified: None,
            mode: parse_unix_perm(perm),
        });
    }
    None
}

fn parse_unix_perm(s: &str) -> Option<u32> {
    let b = s.as_bytes();
    if b.len() < 10 {
        return None;
    }
    let mut mode = 0u32;
    let bits = [
        (1, b'r', 0o400),
        (2, b'w', 0o200),
        (3, b'x', 0o100),
        (4, b'r', 0o040),
        (5, b'w', 0o020),
        (6, b'x', 0o010),
        (7, b'r', 0o004),
        (8, b'w', 0o002),
        (9, b'x', 0o001),
    ];
    for (idx, ch, bit) in bits {
        if b[idx] == ch {
            mode |= bit;
        }
    }
    Some(mode)
}
