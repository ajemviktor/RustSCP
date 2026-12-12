use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Protocol {
    Sftp,
    Scp,
    Ftp,
    Ftps,
}

impl Protocol {
    pub const ALL: [Protocol; 4] = [Protocol::Sftp, Protocol::Scp, Protocol::Ftp, Protocol::Ftps];

    pub fn label(&self) -> &'static str {
        match self {
            Protocol::Sftp => "SFTP",
            Protocol::Scp => "SCP",
            Protocol::Ftp => "FTP",
            Protocol::Ftps => "FTPS",
        }
    }

    pub fn default_port(&self) -> u16 {
        match self {
            Protocol::Sftp | Protocol::Scp => 22,
            Protocol::Ftp | Protocol::Ftps => 21,
        }
    }

    pub fn is_ssh(&self) -> bool {
        matches!(self, Protocol::Sftp | Protocol::Scp)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Site {
    pub name: String,
    pub protocol: Protocol,
    pub host: String,
    pub port: u16,
    pub username: String,
    #[serde(default)]
    pub password: String,
    #[serde(default)]
    pub key_path: String,
    #[serde(default)]
    pub key_passphrase: String,
    #[serde(default)]
    pub remote_path: String,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            name: String::new(),
            protocol: Protocol::Sftp,
            host: String::new(),
            port: 22,
            username: String::new(),
            password: String::new(),
            key_path: String::new(),
            key_passphrase: String::new(),
            remote_path: String::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct FileEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified: Option<i64>,
    pub mode: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct TransferItem {
    pub id: u64,
    pub label: String,
    pub direction: TransferDir,
    pub done: u64,
    pub total: u64,
    pub status: TransferStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransferDir {
    Upload,
    Download,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TransferStatus {
    Running,
    Done,
    Error(String),
}

pub enum RemoteCmd {
    Connect(Site),
    Disconnect,
    List(String),
    Upload {
        local: PathBuf,
        remote_dir: String,
        transfer_id: u64,
    },
    UploadFileExact {
        local: PathBuf,
        remote_path: String,
        transfer_id: u64,
    },
    Download {
        remote_path: String,
        is_dir: bool,
        local_dir: PathBuf,
        transfer_id: u64,
    },
    DownloadToExact {
        remote_path: String,
        local_path: PathBuf,
        open_after: bool,
        transfer_id: u64,
    },
    Mkdir(String),
    Rename {
        from: String,
        to: String,
    },
    Delete {
        path: String,
        is_dir: bool,
    },
    Chmod {
        path: String,
        mode: u32,
    },
}

pub enum UiEvent {
    Connected {
        label: String,
        cwd: String,
    },
    Disconnected,
    Listed {
        path: String,
        entries: Vec<FileEntry>,
    },
    TransferProgress {
        id: u64,
        label: String,
        direction: TransferDir,
        done: u64,
        total: u64,
    },
    TransferDone {
        id: u64,
        refresh_remote: bool,
        refresh_local: bool,
    },
    TransferError {
        id: u64,
        error: String,
    },
    EditReady {
        local_path: PathBuf,
        remote_path: String,
    },
    OpDone {
        refresh_remote: bool,
        message: String,
    },
    SessionExpired(String),
    Error(String),
}

pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let b = bytes as f64;
    if b >= GB {
        format!("{:.1} GB", b / GB)
    } else if b >= MB {
        format!("{:.1} MB", b / MB)
    } else if b >= KB {
        format!("{:.1} KB", b / KB)
    } else {
        format!("{} B", bytes)
    }
}

pub fn format_mode(mode: Option<u32>) -> String {
    match mode {
        Some(m) => format!("{:o}", m & 0o7777),
        None => "-".to_string(),
    }
}

pub fn format_time(ts: Option<i64>) -> String {
    match ts.and_then(|t| chrono::DateTime::from_timestamp(t, 0)) {
        Some(dt) => dt.with_timezone(&chrono::Local).format("%Y-%m-%d %H:%M").to_string(),
        None => "-".to_string(),
    }
}

pub fn join_remote(base: &str, name: &str) -> String {
    let b = base.trim_end_matches('/');
    if b.is_empty() {
        format!("/{}", name.trim_start_matches('/'))
    } else {
        format!("{}/{}", b, name.trim_start_matches('/'))
    }
}

pub fn parent_remote(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() || trimmed == "/" {
        return "/".to_string();
    }
    match trimmed.rfind('/') {
        Some(0) => "/".to_string(),
        Some(idx) => trimmed[..idx].to_string(),
        None => "/".to_string(),
    }
}

pub fn remote_file_name(path: &str) -> &str {
    path.trim_end_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(path)
}
