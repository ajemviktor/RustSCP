use crate::models::{
    format_mode, format_size, format_time, join_remote, parent_remote, FileEntry, Protocol,
    RemoteCmd, Site, TransferDir, TransferItem, TransferStatus, UiEvent,
};
use crate::remote;
use crate::storage;
use crate::watcher::EditWatcher;
use eframe::egui::{self, Color32, RichText, Stroke, Vec2};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Instant;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EditorChoice {
    System,
    BuiltIn,
    Custom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortCol {
    Name,
    Size,
    Perm,
    Modified,
}

enum Dialog {
    None,
    Help,
    SessionExpired(String),
    EditorPrefs(String),
    EditSite { idx: usize, draft: Site },
    RenameSite { idx: usize, name: String },
    Editor {
        remote_path: String,
        local_path: PathBuf,
        content: String,
        dirty: bool,
    },
    RemoteMkdir(String),
    RemoteNewFile(String),
    RemoteRename { from: String, name: String },
    RemoteChmod { path: String, mode: String },
    RemoteDelete { path: String, is_dir: bool, name: String },
    LocalMkdir(String),
    LocalNewFile(String),
    LocalRename { from: PathBuf, name: String },
    LocalDelete { path: PathBuf, name: String },
}

pub struct RustScpApp {
    cmd_tx: Sender<RemoteCmd>,
    ev_rx: Receiver<UiEvent>,

    quick: Site,
    sites: Vec<Site>,
    site_menu_idx: Option<usize>,

    connected_label: Option<String>,
    connected_at: Option<Instant>,
    connecting: bool,
    last_site: Option<Site>,

    local_dir: PathBuf,
    local_dir_input: String,
    local_entries: Vec<FileEntry>,
    local_selected: HashSet<usize>,
    local_drag_start: Option<egui::Pos2>,

    remote_dir: String,
    remote_dir_input: String,
    remote_entries: Vec<FileEntry>,
    remote_selected: HashSet<usize>,
    remote_drag_start: Option<egui::Pos2>,

    transfers: Vec<TransferItem>,
    next_transfer_id: u64,
    status: String,
    status_error: bool,

    dialog: Dialog,
    split_ratio: f32,
    editor_choice: EditorChoice,
    custom_editor: String,
    pending_editors: HashMap<String, EditorChoice>,
    internal_drag: Option<InternalDrag>,
    internal_drag_origin: Option<egui::Pos2>,
    internal_drag_active: bool,
    local_pane_rect: egui::Rect,
    remote_pane_rect: egui::Rect,
    local_up_rect: egui::Rect,
    remote_up_rect: egui::Rect,
    local_folder_rects: Vec<(String, egui::Rect)>,
    remote_folder_rects: Vec<(String, egui::Rect)>,
    sort_col: SortCol,
    sort_asc: bool,
    filter_text: String,
    hide_hidden: bool,
    compare_dirs: bool,
    sync_browse: bool,
    queue_open: bool,
    watcher: EditWatcher,
    last_watch_poll: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InternalDrag {
    LocalToRemote,
    RemoteToLocal,
}

impl RustScpApp {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        apply_dark_theme(&cc.egui_ctx);
        let (cmd_tx, cmd_rx) = channel();
        let (ev_tx, ev_rx) = channel();
        remote::spawn_worker(cmd_rx, ev_tx, cc.egui_ctx.clone());

        let local_dir = directories::UserDirs::new()
            .map(|u| u.home_dir().to_path_buf())
            .unwrap_or_else(|| PathBuf::from("/"));
        let local_dir_input = local_dir.to_string_lossy().to_string();
        let sites = storage::load_sites();

        let mut app = Self {
            cmd_tx,
            ev_rx,
            quick: Site::default(),
            sites,
            site_menu_idx: None,
            connected_label: None,
            connected_at: None,
            connecting: false,
            last_site: None,
            local_dir,
            local_dir_input,
            local_entries: Vec::new(),
            local_selected: HashSet::new(),
            local_drag_start: None,
            remote_dir: "/".to_string(),
            remote_dir_input: "/".to_string(),
            remote_entries: Vec::new(),
            remote_selected: HashSet::new(),
            remote_drag_start: None,
            transfers: Vec::new(),
            next_transfer_id: 1,
            status: "Ready".to_string(),
            status_error: false,
            dialog: Dialog::None,
            split_ratio: 0.5,
            editor_choice: EditorChoice::System,
            custom_editor: String::new(),
            pending_editors: HashMap::new(),
            internal_drag: None,
            internal_drag_origin: None,
            internal_drag_active: false,
            local_pane_rect: egui::Rect::NOTHING,
            remote_pane_rect: egui::Rect::NOTHING,
            local_up_rect: egui::Rect::NOTHING,
            remote_up_rect: egui::Rect::NOTHING,
            local_folder_rects: Vec::new(),
            remote_folder_rects: Vec::new(),
            sort_col: SortCol::Name,
            sort_asc: true,
            filter_text: String::new(),
            hide_hidden: false,
            compare_dirs: false,
            sync_browse: false,
            queue_open: false,
            watcher: EditWatcher::new(),
            last_watch_poll: Instant::now(),
        };
        app.refresh_local();
        app
    }

    fn set_status(&mut self, msg: impl Into<String>, is_err: bool) {
        self.status = msg.into();
        self.status_error = is_err;
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_transfer_id;
        self.next_transfer_id += 1;
        id
    }

    fn connect_site(&mut self, site: Site) {
        if site.host.trim().is_empty() {
            self.set_status("Host is required", true);
            return;
        }
        self.connecting = true;
        self.last_site = Some(site.clone());
        self.set_status(format!("Connecting to {}:{}...", site.host, site.port), false);
        let _ = self.cmd_tx.send(RemoteCmd::Connect(site));
    }

    fn disconnect(&mut self) {
        self.watcher.clear();
        let _ = self.cmd_tx.send(RemoteCmd::Disconnect);
    }

    fn sort_entries(&self, entries: &mut [FileEntry]) {
        let col = self.sort_col;
        let asc = self.sort_asc;
        entries.sort_by(|a, b| {
            let dir_cmp = b.is_dir.cmp(&a.is_dir);
            if dir_cmp != std::cmp::Ordering::Equal {
                return dir_cmp;
            }
            let ord = match col {
                SortCol::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                SortCol::Size => a.size.cmp(&b.size),
                SortCol::Perm => a.mode.unwrap_or(0).cmp(&b.mode.unwrap_or(0)),
                SortCol::Modified => a.modified.unwrap_or(0).cmp(&b.modified.unwrap_or(0)),
            };
            if asc { ord } else { ord.reverse() }
        });
    }

    fn toggle_sort(&mut self, col: SortCol) {
        if self.sort_col == col {
            self.sort_asc = !self.sort_asc;
        } else {
            self.sort_col = col;
            self.sort_asc = true;
        }
        let mut l = std::mem::take(&mut self.local_entries);
        self.sort_entries(&mut l);
        self.local_entries = l;
        let mut r = std::mem::take(&mut self.remote_entries);
        self.sort_entries(&mut r);
        self.remote_entries = r;
    }

    fn entry_visible(&self, name: &str) -> bool {
        if self.hide_hidden && name.starts_with('.') {
            return false;
        }
        let q = self.filter_text.trim();
        if q.is_empty() {
            return true;
        }
        name.to_lowercase().contains(&q.to_lowercase())
    }

    fn compare_color(&self, entry: &FileEntry, is_local: bool) -> Option<Color32> {
        if !self.compare_dirs || self.connected_label.is_none() {
            return None;
        }
        let other = if is_local {
            &self.remote_entries
        } else {
            &self.local_entries
        };
        let Some(match_e) = other.iter().find(|o| o.name == entry.name && o.is_dir == entry.is_dir) else {
            return Some(Color32::from_rgb(235, 195, 85));
        };
        if !entry.is_dir {
            if entry.size != match_e.size {
                return Some(Color32::from_rgb(235, 110, 110));
            }
            if let (Some(a), Some(b)) = (entry.modified, match_e.modified) {
                if a > b + 2 {
                    return Some(Color32::from_rgb(120, 215, 140));
                }
            }
        }
        None
    }

    fn refresh_local(&mut self) {
        let mut entries = Vec::new();
        if let Ok(rd) = fs::read_dir(&self.local_dir) {
            for item in rd.flatten() {
                let Ok(meta) = item.metadata() else { continue };
                let name = item.file_name().to_string_lossy().to_string();
                let is_dir = meta.is_dir();
                let size = if is_dir { 0 } else { meta.len() };
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64);
                let mode = Some(meta.permissions().mode());
                entries.push(FileEntry {
                    name,
                    is_dir,
                    size,
                    modified,
                    mode,
                });
            }
        }
        self.sort_entries(&mut entries);
        self.local_entries = entries;
        self.local_selected.clear();
        self.local_dir_input = self.local_dir.to_string_lossy().to_string();
    }

    fn refresh_remote(&mut self) {
        if self.connected_label.is_some() {
            let _ = self.cmd_tx.send(RemoteCmd::List(self.remote_dir.clone()));
        }
    }

    fn upload_selected_to(&mut self, remote_dest: &str) {
        if self.connected_label.is_none() || self.local_selected.is_empty() {
            return;
        }
        let mut indices: Vec<usize> = self.local_selected.iter().copied().collect();
        indices.sort();
        for idx in indices {
            let Some((name, size)) = self
                .local_entries
                .get(idx)
                .map(|e| (e.name.clone(), e.size))
            else {
                continue;
            };
            let local = self.local_dir.join(&name);
            let id = self.next_id();
            self.transfers.push(TransferItem {
                id,
                label: name,
                direction: TransferDir::Upload,
                done: 0,
                total: size,
                status: TransferStatus::Running,
            });
            let _ = self.cmd_tx.send(RemoteCmd::Upload {
                local,
                remote_dir: remote_dest.to_string(),
                transfer_id: id,
            });
        }
    }

    fn upload_selected(&mut self) {
        let dest = self.remote_dir.clone();
        self.upload_selected_to(&dest);
    }

    fn download_selected_to(&mut self, local_dest: &Path) {
        if self.connected_label.is_none() || self.remote_selected.is_empty() {
            return;
        }
        let mut indices: Vec<usize> = self.remote_selected.iter().copied().collect();
        indices.sort();
        for idx in indices {
            let Some((name, is_dir, size)) = self
                .remote_entries
                .get(idx)
                .map(|e| (e.name.clone(), e.is_dir, e.size))
            else {
                continue;
            };
            let remote_path = join_remote(&self.remote_dir, &name);
            let id = self.next_id();
            self.transfers.push(TransferItem {
                id,
                label: name,
                direction: TransferDir::Download,
                done: 0,
                total: size,
                status: TransferStatus::Running,
            });
            let _ = self.cmd_tx.send(RemoteCmd::Download {
                remote_path,
                is_dir,
                local_dir: local_dest.to_path_buf(),
                transfer_id: id,
            });
        }
    }

    fn download_selected(&mut self) {
        let dest = self.local_dir.clone();
        self.download_selected_to(&dest);
    }

    fn edit_remote_selected(&mut self, override_choice: Option<EditorChoice>) {
        if self.connected_label.is_none() {
            return;
        }
        let Some(&idx) = self.remote_selected.iter().next() else { return };
        let Some((name, is_dir, size)) = self
            .remote_entries
            .get(idx)
            .map(|e| (e.name.clone(), e.is_dir, e.size))
        else {
            return;
        };
        if is_dir {
            return;
        }
        let choice = override_choice.unwrap_or(self.editor_choice);
        if choice == EditorChoice::Custom && self.custom_editor.trim().is_empty() {
            self.dialog = Dialog::EditorPrefs(self.custom_editor.clone());
            self.set_status("Set a custom editor command first", true);
            return;
        }
        let remote_path = join_remote(&self.remote_dir, &name);
        self.pending_editors.insert(remote_path.clone(), choice);
        let local_path = self.watcher.temp_path_for(&remote_path);
        let id = self.next_id();
        self.transfers.push(TransferItem {
            id,
            label: name,
            direction: TransferDir::Download,
            done: 0,
            total: size,
            status: TransferStatus::Running,
        });
        let _ = self.cmd_tx.send(RemoteCmd::DownloadToExact {
            remote_path,
            local_path,
            open_after: true,
            transfer_id: id,
        });
    }

    fn upload_paths(&mut self, paths: Vec<PathBuf>) {
        if self.connected_label.is_none() {
            self.set_status("Connect before dropping files", true);
            return;
        }
        for local in paths {
            let name = local
                .file_name()
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or_else(|| "file".to_string());
            let size = fs::metadata(&local).map(|m| m.len()).unwrap_or(0);
            let id = self.next_id();
            self.transfers.push(TransferItem {
                id,
                label: name,
                direction: TransferDir::Upload,
                done: 0,
                total: size,
                status: TransferStatus::Running,
            });
            let _ = self.cmd_tx.send(RemoteCmd::Upload {
                local,
                remote_dir: self.remote_dir.clone(),
                transfer_id: id,
            });
        }
    }

    fn drain_events(&mut self) {
        while let Ok(ev) = self.ev_rx.try_recv() {
            match ev {
                UiEvent::Connected { label, cwd } => {
                    self.connecting = false;
                    self.connected_label = Some(label.clone());
                    self.connected_at = Some(Instant::now());
                    self.remote_dir = cwd.clone();
                    self.remote_dir_input = cwd;
                    self.set_status(format!("Connected: {label}"), false);
                }
                UiEvent::Disconnected => {
                    self.connecting = false;
                    self.connected_label = None;
                    self.connected_at = None;
                    self.remote_entries.clear();
                    self.remote_selected.clear();
                    self.set_status("Disconnected", false);
                }
                UiEvent::Listed { path, mut entries } => {
                    self.sort_entries(&mut entries);
                    self.remote_dir = path.clone();
                    self.remote_dir_input = path;
                    self.remote_entries = entries;
                    self.remote_selected.clear();
                }
                UiEvent::TransferProgress {
                    id,
                    label,
                    direction,
                    done,
                    total,
                } => {
                    if let Some(t) = self.transfers.iter_mut().find(|x| x.id == id) {
                        t.done = done;
                        t.total = total;
                    } else {
                        self.transfers.push(TransferItem {
                            id,
                            label,
                            direction,
                            done,
                            total,
                            status: TransferStatus::Running,
                        });
                    }
                }
                UiEvent::TransferDone {
                    id,
                    refresh_remote,
                    refresh_local,
                } => {
                    if let Some(t) = self.transfers.iter_mut().find(|x| x.id == id) {
                        t.done = t.total;
                        t.status = TransferStatus::Done;
                    }
                    if refresh_remote {
                        self.refresh_remote();
                    }
                    if refresh_local {
                        self.refresh_local();
                    }
                    if self.transfers.len() > 20 {
                        self.transfers.retain(|t| matches!(t.status, TransferStatus::Running));
                    }
                }
                UiEvent::TransferError { id, error } => {
                    if let Some(t) = self.transfers.iter_mut().find(|x| x.id == id) {
                        t.status = TransferStatus::Error(error.clone());
                    }
                    self.set_status(error, true);
                }
                UiEvent::EditReady {
                    local_path,
                    remote_path,
                } => {
                    let choice = self
                        .pending_editors
                        .remove(&remote_path)
                        .unwrap_or(self.editor_choice);
                    match choice {
                        EditorChoice::BuiltIn => match fs::read_to_string(&local_path) {
                            Ok(content) => {
                                self.dialog = Dialog::Editor {
                                    remote_path: remote_path.clone(),
                                    local_path,
                                    content,
                                    dirty: false,
                                };
                                self.set_status(format!("Editing {remote_path} (built-in)"), false);
                            }
                            Err(e) => {
                                self.set_status(format!("Cannot open as text: {e}"), true);
                            }
                        },
                        EditorChoice::Custom => {
                            let cmd = self.custom_editor.trim().to_string();
                            self.watcher.track(local_path.clone(), remote_path.clone());
                            if let Err(e) = spawn_custom_editor(&cmd, &local_path) {
                                self.set_status(format!("Editor '{cmd}' failed: {e}"), true);
                            } else {
                                self.set_status(
                                    format!("Editing {remote_path} ({cmd}, auto-upload on save)"),
                                    false,
                                );
                            }
                        }
                        EditorChoice::System => {
                            self.watcher.track(local_path.clone(), remote_path.clone());
                            match spawn_system_editor(&local_path) {
                                Ok(used) => {
                                    self.set_status(
                                        format!("Editing {remote_path} ({used}, auto-upload on save)"),
                                        false,
                                    );
                                }
                                Err(e) => {
                                    self.set_status(format!("No system editor worked: {e}"), true);
                                }
                            }
                        }
                    }
                }
                UiEvent::OpDone {
                    refresh_remote,
                    message,
                } => {
                    self.set_status(message, false);
                    if refresh_remote {
                        self.refresh_remote();
                    }
                }
                UiEvent::SessionExpired(reason) => {
                    self.connecting = false;
                    self.connected_label = None;
                    self.connected_at = None;
                    self.dialog = Dialog::SessionExpired(reason.clone());
                    self.set_status(format!("Session expired: {reason}"), true);
                }
                UiEvent::Error(e) => {
                    self.connecting = false;
                    self.set_status(e, true);
                }
            }
        }
    }

    fn poll_watcher(&mut self) {
        if self.connected_label.is_none() || self.watcher.is_empty() {
            return;
        }
        if self.last_watch_poll.elapsed().as_millis() < 700 {
            return;
        }
        self.last_watch_poll = Instant::now();
        for (local_path, remote_path) in self.watcher.poll_changed() {
            let id = self.next_id();
            let size = fs::metadata(&local_path).map(|m| m.len()).unwrap_or(0);
            self.transfers.push(TransferItem {
                id,
                label: format!("↻ {}", remote_path.rsplit('/').next().unwrap_or("file")),
                direction: TransferDir::Upload,
                done: 0,
                total: size,
                status: TransferStatus::Running,
            });
            let _ = self.cmd_tx.send(RemoteCmd::UploadFileExact {
                local: local_path,
                remote_path,
                transfer_id: id,
            });
        }
    }

    fn render_top_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let prev = self.quick.protocol;
            egui::ComboBox::from_id_salt("proto")
                .width(68.0)
                .selected_text(self.quick.protocol.label())
                .show_ui(ui, |ui| {
                    for p in Protocol::ALL {
                        ui.selectable_value(&mut self.quick.protocol, p, p.label());
                    }
                });
            if prev != self.quick.protocol && self.quick.port == prev.default_port() {
                self.quick.port = self.quick.protocol.default_port();
            }

            ui.add(
                egui::TextEdit::singleline(&mut self.quick.host)
                    .hint_text("host")
                    .desired_width(240.0),
            );
            let mut port_str = self.quick.port.to_string();
            if ui
                .add(egui::TextEdit::singleline(&mut port_str).desired_width(52.0))
                .changed()
            {
                if let Ok(p) = port_str.parse::<u16>() {
                    self.quick.port = p;
                }
            }
            ui.add(
                egui::TextEdit::singleline(&mut self.quick.username)
                    .hint_text("user")
                    .desired_width(180.0),
            );
            ui.add(
                egui::TextEdit::singleline(&mut self.quick.password)
                    .hint_text("password")
                    .password(true)
                    .desired_width(140.0),
            );

            if self.connected_label.is_some() {
                if ui.button("Disconnect").clicked() {
                    self.disconnect();
                }
            } else if ui
                .add_enabled(!self.connecting, egui::Button::new("Connect"))
                .clicked()
            {
                let site = self.quick.clone();
                self.connect_site(site);
            }

            let drop_resp = ui.button("▾");

            let mut connect_now: Option<Site> = None;
            let mut rename_target: Option<(usize, String)> = None;
            let mut edit_target: Option<(usize, Site)> = None;
            let mut delete_idx: Option<usize> = None;

            egui::Popup::menu(&drop_resp)
                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                .show(|ui| {
                    ui.set_min_width(240.0);
                    if ui.button("Save current").clicked() {
                        if !self.quick.host.trim().is_empty() {
                            self.sites.push(self.quick.clone());
                            if let Err(e) = storage::save_sites(&self.sites) {
                                self.set_status(format!("Save failed: {e}"), true);
                            } else {
                                self.set_status("Saved to sites.json", false);
                            }
                        }
                        ui.close();
                    }
                    if ui.button("Clear fields").clicked() {
                        self.quick = Site::default();
                        ui.close();
                    }
                    ui.separator();

                    if self.sites.is_empty() {
                        ui.label(RichText::new("No saved sites").weak().italics());
                    } else {
                        for (i, s) in self.sites.iter().enumerate() {
                            let info = if !s.username.is_empty() {
                                format!(
                                    "{}://{}:{} ({})",
                                    s.protocol.label().to_lowercase(),
                                    s.host,
                                    s.port,
                                    s.username
                                )
                            } else {
                                format!(
                                    "{}://{}:{}",
                                    s.protocol.label().to_lowercase(),
                                    s.host,
                                    s.port
                                )
                            };
                            let label = if !s.name.trim().is_empty() {
                                format!("{}  —  {}", s.name, info)
                            } else {
                                info
                            };
                            ui.horizontal(|ui| {
                                let resp = ui.button(label);
                                if resp.clicked() {
                                    connect_now = Some(s.clone());
                                    self.site_menu_idx = None;
                                    ui.close();
                                }
                                if resp.secondary_clicked() {
                                    self.site_menu_idx = if self.site_menu_idx == Some(i) {
                                        None
                                    } else {
                                        Some(i)
                                    };
                                }
                                ui.menu_button("⋮", |ui| {
                                    if ui.button("Display name").clicked() {
                                        rename_target = Some((i, s.name.clone()));
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                    if ui.button("Edit").clicked() {
                                        edit_target = Some((i, s.clone()));
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                    if ui.button("Delete").clicked() {
                                        delete_idx = Some(i);
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                });
                                if self.site_menu_idx == Some(i) {
                                    if ui.small_button("Display name").clicked() {
                                        rename_target = Some((i, s.name.clone()));
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                    if ui.small_button("Edit").clicked() {
                                        edit_target = Some((i, s.clone()));
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                    if ui.small_button("Delete").clicked() {
                                        delete_idx = Some(i);
                                        self.site_menu_idx = None;
                                        ui.close();
                                    }
                                }
                            });
                        }
                    }
                });

            if let Some(i) = delete_idx {
                self.sites.remove(i);
                let _ = storage::save_sites(&self.sites);
                self.set_status("Deleted saved site", false);
            }
            if let Some((idx, name)) = rename_target {
                self.dialog = Dialog::RenameSite { idx, name };
            }
            if let Some((idx, draft)) = edit_target {
                self.dialog = Dialog::EditSite { idx, draft };
            }
            if let Some(site) = connect_now {
                self.quick = site.clone();
                self.connect_site(site);
            }

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let help_resp = ui.button("Help");
                egui::Popup::menu(&help_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(340.0);
                        ui.label(RichText::new("Help & Keybinds").strong());
                        ui.separator();
                        egui::Grid::new("help_popup_grid")
                            .num_columns(2)
                            .spacing([16.0, 5.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("Double-click dir").strong());
                                ui.label("Open directory");
                                ui.end_row();
                                ui.label(RichText::new("Double-click file").strong());
                                ui.label("Upload (local) / Edit (remote)");
                                ui.end_row();
                                ui.label(RichText::new("Drag item ↔ pane").strong());
                                ui.label("Upload / Download");
                                ui.end_row();
                                ui.label(RichText::new("Drag empty area").strong());
                                ui.label("Multi-select box");
                                ui.end_row();
                                ui.label(RichText::new("Ctrl + Click").strong());
                                ui.label("Toggle single selection");
                                ui.end_row();
                                ui.label(RichText::new("Click outside").strong());
                                ui.label("Clear selection");
                                ui.end_row();
                                ui.label(RichText::new("Right-click").strong());
                                ui.label("File / folder actions");
                                ui.end_row();
                                ui.label(RichText::new("F5").strong());
                                ui.label("Refresh both panes");
                                ui.end_row();
                                ui.label(RichText::new("Ctrl + S").strong());
                                ui.label("Save in built-in editor");
                                ui.end_row();
                                ui.label(RichText::new("Enter (path bar)").strong());
                                ui.label("Navigate to path");
                                ui.end_row();
                            });
                    });

                let ed_resp = ui.button("Editor");
                egui::Popup::menu(&ed_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(300.0);
                        ui.label(RichText::new("Default editor").strong());
                        ui.separator();
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::System,
                            "System (Linux default)",
                        );
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::BuiltIn,
                            "Built-in dark editor (Ctrl+S)",
                        );
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::Custom,
                            "Custom program",
                        );
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.custom_editor)
                                    .hint_text("code, zed, kate, gedit...")
                                    .desired_width(190.0),
                            );
                            if ui.small_button("Browse...").clicked() {
                                if let Some(f) = rfd::FileDialog::new().pick_file() {
                                    self.custom_editor = f.to_string_lossy().to_string();
                                    self.editor_choice = EditorChoice::Custom;
                                }
                            }
                        });
                    });

                let tools_label = if self.compare_dirs || self.sync_browse || !self.filter_text.is_empty() || self.hide_hidden {
                    "Tools •"
                } else {
                    "Tools"
                };
                let tools_resp = ui.button(tools_label);
                egui::Popup::menu(&tools_resp)
                    .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                    .show(|ui| {
                        ui.set_min_width(260.0);
                        ui.label(RichText::new("Filter & View").strong());
                        ui.separator();
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.filter_text)
                                    .hint_text("Filter filename...")
                                    .desired_width(180.0),
                            );
                            if ui.small_button("×").clicked() {
                                self.filter_text.clear();
                            }
                        });
                        ui.checkbox(&mut self.hide_hidden, "Hide hidden files (.*)");
                        ui.separator();
                        ui.label(RichText::new("WinSCP / FileZilla").strong());
                        ui.checkbox(&mut self.compare_dirs, "Compare directories (color)");
                        if self.compare_dirs {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("■").color(Color32::from_rgb(235, 195, 85)));
                                ui.label(RichText::new("Only one side").small().weak());
                                ui.label(RichText::new("■").color(Color32::from_rgb(120, 215, 140)));
                                ui.label(RichText::new("Newer").small().weak());
                                ui.label(RichText::new("■").color(Color32::from_rgb(235, 110, 110)));
                                ui.label(RichText::new("Diff size").small().weak());
                            });
                        }
                        ui.checkbox(&mut self.sync_browse, "Synchronized browsing");
                    });
            });
        });
    }

    fn move_local_selected(&mut self, dest_dir: &Path) {
        let mut indices: Vec<usize> = self.local_selected.iter().copied().collect();
        indices.sort();
        for idx in indices {
            let Some(e) = self.local_entries.get(idx) else { continue };
            let from = self.local_dir.join(&e.name);
            let to = dest_dir.join(&e.name);
            if from != to {
                if let Err(err) = fs::rename(&from, &to) {
                    self.set_status(format!("Move failed: {err}"), true);
                }
            }
        }
        self.refresh_local();
    }

    fn move_remote_selected(&mut self, dest_dir: &str) {
        let mut indices: Vec<usize> = self.remote_selected.iter().copied().collect();
        indices.sort();
        for idx in indices {
            let Some(e) = self.remote_entries.get(idx) else { continue };
            let from = join_remote(&self.remote_dir, &e.name);
            let to = join_remote(dest_dir, &e.name);
            if from != to {
                let _ = self.cmd_tx.send(RemoteCmd::Rename { from, to });
            }
        }
    }

    fn render_local_pane(&mut self, ui: &mut egui::Ui) {
        self.local_folder_rects.clear();
        ui.horizontal(|ui| {
            ui.label(RichText::new("LOCAL").strong().color(Color32::from_gray(175)));
            let up_resp = icon_button(ui, true, NavIcon::Up, "Up (drop here to move up)");
            self.local_up_rect = up_resp.rect;
            if up_resp.clicked() {
                if let Some(p) = self.local_dir.parent().map(|p| p.to_path_buf()) {
                    self.local_dir = p;
                    self.refresh_local();
                    if self.sync_browse && self.connected_label.is_some() {
                        let rp = parent_remote(&self.remote_dir);
                        let _ = self.cmd_tx.send(RemoteCmd::List(rp));
                    }
                }
            }
            if icon_button(ui, true, NavIcon::Refresh, "Refresh").clicked() {
                self.refresh_local();
            }
            if icon_button(ui, true, NavIcon::Home, "Home").clicked() {
                if let Some(u) = directories::UserDirs::new() {
                    self.local_dir = u.home_dir().to_path_buf();
                    self.refresh_local();
                }
            }
            let avail = (ui.available_width() - 8.0).max(80.0);
            let resp = ui.add(
                egui::TextEdit::singleline(&mut self.local_dir_input).desired_width(avail),
            );
            if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let p = PathBuf::from(self.local_dir_input.trim());
                if p.is_dir() {
                    self.local_dir = p;
                    self.refresh_local();
                }
            }
        });

        ui.separator();

        let pane_rect = ui.available_rect_before_wrap();
        let mut open_dir: Option<String> = None;
        let mut do_upload = false;
        let mut ctx_action: Option<(&str, usize)> = None;
        let mut ctx_mkdir = false;
        let mut ctx_local_new_file = false;
        let mut ctx_refresh = false;
        let bg_local = ui.interact(
            pane_rect,
            ui.scope_id().with("local_bg_ctx"),
            egui::Sense::click(),
        );
        bg_local.context_menu(|ui| {
            if ui.button("New directory").clicked() {
                ctx_mkdir = true;
                ui.close();
            }
            if ui.button("New text file").clicked() {
                ctx_local_new_file = true;
                ui.close();
            }
            ui.separator();
            if ui.button("Refresh").clicked() {
                ctx_refresh = true;
                ui.close();
            }
        });
        let mut click_sort: Option<SortCol> = None;
        let mut row_rects: Vec<(usize, egui::Rect, egui::Rect)> =
            Vec::with_capacity(self.local_entries.len());
        let ctrl = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        egui::ScrollArea::vertical()
            .id_salt("local_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("local_grid")
                    .num_columns(3)
                    .striped(true)
                    .spacing([12.0, 3.0])
                    .min_col_width(50.0)
                    .show(ui, |ui| {
                        for (col, title) in [
                            (SortCol::Name, "Name"),
                            (SortCol::Size, "Size"),
                            (SortCol::Modified, "Modified"),
                        ] {
                            let label = if self.sort_col == col {
                                format!("{title} {}", if self.sort_asc { "▲" } else { "▼" })
                            } else {
                                title.to_string()
                            };
                            if ui.selectable_label(false, RichText::new(label).weak()).clicked() {
                                click_sort = Some(col);
                            }
                        }
                        ui.end_row();

                        let connected = self.connected_label.is_some();
                        for (i, e) in self.local_entries.iter().enumerate() {
                            if !self.entry_visible(&e.name) {
                                continue;
                            }
                            let selected = self.local_selected.contains(&i);
                            let name_color = self.compare_color(e, true);
                            let name_rt = match name_color {
                                Some(c) => RichText::new(&e.name).color(c),
                                None => RichText::new(&e.name),
                            };
                            let resp = ui.horizontal(|ui| {
                                draw_entry_icon(ui, e.is_dir, &e.name);
                                ui.selectable_label(selected, name_rt)
                            }).inner;
                            let row_rect = egui::Rect::from_min_max(
                                egui::pos2(pane_rect.left(), resp.rect.top()),
                                egui::pos2(pane_rect.right(), resp.rect.bottom()),
                            );
                            let hit_rect = egui::Rect::from_min_max(
                                egui::pos2(resp.rect.left() - 22.0, resp.rect.top()),
                                resp.rect.max,
                            );
                            if e.is_dir {
                                self.local_folder_rects.push((e.name.clone(), row_rect));
                            }
                            row_rects.push((i, row_rect, hit_rect));
                            if resp.clicked() {
                                self.remote_selected.clear();
                                if ctrl {
                                    if !self.local_selected.insert(i) {
                                        self.local_selected.remove(&i);
                                    }
                                } else {
                                    self.local_selected.clear();
                                    self.local_selected.insert(i);
                                }
                            } else if resp.secondary_clicked() && !selected {
                                self.remote_selected.clear();
                                self.local_selected.clear();
                                self.local_selected.insert(i);
                            }
                            if resp.drag_started() {
                                if !selected {
                                    self.remote_selected.clear();
                                    self.local_selected.clear();
                                    self.local_selected.insert(i);
                                }
                                self.internal_drag = Some(InternalDrag::LocalToRemote);
                            }
                            if resp.double_clicked() {
                                if e.is_dir {
                                    open_dir = Some(e.name.clone());
                                } else {
                                    self.local_selected.clear();
                                    self.local_selected.insert(i);
                                    do_upload = true;
                                }
                            }
                            resp.context_menu(|ui| {
                                if e.is_dir && ui.button("Open").clicked() {
                                    open_dir = Some(e.name.clone());
                                    ui.close();
                                }
                                if connected && ui.button("Upload →").clicked() {
                                    ctx_action = Some(("upload", i));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("New directory").clicked() {
                                    ctx_mkdir = true;
                                    ui.close();
                                }
                                if ui.button("Rename").clicked() {
                                    ctx_action = Some(("rename", i));
                                    ui.close();
                                }
                                if ui.button("Delete").clicked() {
                                    ctx_action = Some(("delete", i));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Refresh").clicked() {
                                    ctx_refresh = true;
                                    ui.close();
                                }
                            });
                            let sz = if e.is_dir {
                                "-".to_string()
                            } else {
                                format_size(e.size)
                            };
                            ui.label(RichText::new(sz).weak().monospace());
                            ui.label(RichText::new(format_time(e.modified)).weak().monospace());
                            ui.end_row();
                        }
                    });
            });

        if let Some(col) = click_sort {
            self.toggle_sort(col);
        }

        let dialog_open = !matches!(self.dialog, Dialog::None);
        if dialog_open {
            self.local_drag_start = None;
        } else if self.internal_drag.is_none() {
            handle_drag_select(
                ui,
                pane_rect,
                &row_rects,
                &mut self.local_selected,
                &mut self.remote_selected,
                &mut self.local_drag_start,
                &mut self.internal_drag,
                InternalDrag::LocalToRemote,
            );
        }

        if ctx_mkdir {
            self.dialog = Dialog::LocalMkdir(String::new());
        } else if ctx_local_new_file {
            self.dialog = Dialog::LocalNewFile(String::new());
        } else if ctx_refresh {
            self.refresh_local();
        } else if let Some((action, i)) = ctx_action {
            match action {
                "upload" => self.upload_selected(),
                "rename" => {
                    if let Some(e) = self.local_entries.get(i) {
                        self.dialog = Dialog::LocalRename {
                            from: self.local_dir.join(&e.name),
                            name: e.name.clone(),
                        };
                    }
                }
                "delete" => {
                    if let Some(e) = self.local_entries.get(i) {
                        self.dialog = Dialog::LocalDelete {
                            path: self.local_dir.join(&e.name),
                            name: e.name.clone(),
                        };
                    }
                }
                _ => {}
            }
        } else if let Some(name) = open_dir {
            self.local_dir = self.local_dir.join(&name);
            self.refresh_local();
            if self.sync_browse && self.connected_label.is_some() {
                if self.remote_entries.iter().any(|e| e.is_dir && e.name == name) {
                    let rp = join_remote(&self.remote_dir, &name);
                    let _ = self.cmd_tx.send(RemoteCmd::List(rp));
                }
            }
        } else if do_upload {
            self.upload_selected();
        }
    }

    fn render_remote_pane(&mut self, ui: &mut egui::Ui) {
        self.remote_folder_rects.clear();
        let connected = self.connected_label.is_some();
        ui.horizontal(|ui| {
            ui.label(RichText::new("REMOTE").strong().color(Color32::from_gray(175)));
            let up_resp = icon_button(ui, connected, NavIcon::Up, "Up (drop here to move up)");
            self.remote_up_rect = up_resp.rect;
            if up_resp.clicked() {
                let p = parent_remote(&self.remote_dir);
                let _ = self.cmd_tx.send(RemoteCmd::List(p));
                if self.sync_browse {
                    if let Some(lp) = self.local_dir.parent().map(|x| x.to_path_buf()) {
                        self.local_dir = lp;
                        self.refresh_local();
                    }
                }
            }
            if icon_button(ui, connected, NavIcon::Refresh, "Refresh").clicked() {
                self.refresh_remote();
            }
            let avail = (ui.available_width() - 8.0).max(80.0);
            let resp = ui.add_enabled(
                connected,
                egui::TextEdit::singleline(&mut self.remote_dir_input).desired_width(avail),
            );
            if connected && resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                let p = self.remote_dir_input.trim().to_string();
                let _ = self.cmd_tx.send(RemoteCmd::List(p));
            }
        });

        ui.separator();

        if !connected {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new("Not connected").weak());
            });
            return;
        }

        let pane_rect = ui.available_rect_before_wrap();
        let mut open_dir: Option<String> = None;
        let mut do_edit = false;
        let mut ctx_action: Option<(&str, usize)> = None;
        let mut ctx_mkdir = false;
        let mut ctx_remote_new_file = false;
        let mut ctx_refresh = false;
        let bg_remote = ui.interact(
            pane_rect,
            ui.scope_id().with("remote_bg_ctx"),
            egui::Sense::click(),
        );
        bg_remote.context_menu(|ui| {
            if ui.button("New directory").clicked() {
                ctx_mkdir = true;
                ui.close();
            }
            if ui.button("New text file").clicked() {
                ctx_remote_new_file = true;
                ui.close();
            }
            ui.separator();
            if ui.button("Refresh").clicked() {
                ctx_refresh = true;
                ui.close();
            }
        });
        let mut click_sort: Option<SortCol> = None;
        let mut row_rects: Vec<(usize, egui::Rect, egui::Rect)> =
            Vec::with_capacity(self.remote_entries.len());
        let ctrl = ui.input(|i| i.modifiers.ctrl || i.modifiers.command);
        egui::ScrollArea::vertical()
            .id_salt("remote_scroll")
            .auto_shrink([false, false])
            .show(ui, |ui| {
                egui::Grid::new("remote_grid")
                    .num_columns(4)
                    .striped(true)
                    .spacing([12.0, 3.0])
                    .min_col_width(44.0)
                    .show(ui, |ui| {
                        for (col, title) in [
                            (SortCol::Name, "Name"),
                            (SortCol::Size, "Size"),
                            (SortCol::Perm, "Perm"),
                            (SortCol::Modified, "Modified"),
                        ] {
                            let label = if self.sort_col == col {
                                format!("{title} {}", if self.sort_asc { "▲" } else { "▼" })
                            } else {
                                title.to_string()
                            };
                            if ui.selectable_label(false, RichText::new(label).weak()).clicked() {
                                click_sort = Some(col);
                            }
                        }
                        ui.end_row();

                        for (i, e) in self.remote_entries.iter().enumerate() {
                            if !self.entry_visible(&e.name) {
                                continue;
                            }
                            let selected = self.remote_selected.contains(&i);
                            let name_color = self.compare_color(e, false);
                            let name_rt = match name_color {
                                Some(c) => RichText::new(&e.name).color(c),
                                None => RichText::new(&e.name),
                            };
                            let resp = ui.horizontal(|ui| {
                                draw_entry_icon(ui, e.is_dir, &e.name);
                                ui.selectable_label(selected, name_rt)
                            }).inner;
                            let row_rect = egui::Rect::from_min_max(
                                egui::pos2(pane_rect.left(), resp.rect.top()),
                                egui::pos2(pane_rect.right(), resp.rect.bottom()),
                            );
                            let hit_rect = egui::Rect::from_min_max(
                                egui::pos2(resp.rect.left() - 22.0, resp.rect.top()),
                                resp.rect.max,
                            );
                            if e.is_dir {
                                self.remote_folder_rects.push((e.name.clone(), row_rect));
                            }
                            row_rects.push((i, row_rect, hit_rect));
                            if resp.clicked() {
                                self.local_selected.clear();
                                if ctrl {
                                    if !self.remote_selected.insert(i) {
                                        self.remote_selected.remove(&i);
                                    }
                                } else {
                                    self.remote_selected.clear();
                                    self.remote_selected.insert(i);
                                }
                            } else if resp.secondary_clicked() && !selected {
                                self.local_selected.clear();
                                self.remote_selected.clear();
                                self.remote_selected.insert(i);
                            }
                            if resp.drag_started() {
                                if !selected {
                                    self.local_selected.clear();
                                    self.remote_selected.clear();
                                    self.remote_selected.insert(i);
                                }
                                self.internal_drag = Some(InternalDrag::RemoteToLocal);
                            }
                            if resp.double_clicked() {
                                if e.is_dir {
                                    open_dir = Some(join_remote(&self.remote_dir, &e.name));
                                } else {
                                    self.remote_selected.clear();
                                    self.remote_selected.insert(i);
                                    do_edit = true;
                                }
                            }
                            resp.context_menu(|ui| {
                                if e.is_dir {
                                    if ui.button("Open").clicked() {
                                        open_dir = Some(join_remote(&self.remote_dir, &e.name));
                                        ui.close();
                                    }
                                } else {
                                    if ui.button("Open / Edit").clicked() {
                                        ctx_action = Some(("edit_default", i));
                                        ui.close();
                                    }
                                    if ui.button("Edit (built-in)").clicked() {
                                        ctx_action = Some(("edit_builtin", i));
                                        ui.close();
                                    }
                                    if ui.button("Edit (system)").clicked() {
                                        ctx_action = Some(("edit_system", i));
                                        ui.close();
                                    }
                                    if ui.button("Edit (custom)...").clicked() {
                                        ctx_action = Some(("edit_custom", i));
                                        ui.close();
                                    }
                                    if ui.button("Editor settings...").clicked() {
                                        ctx_action = Some(("editor_prefs", i));
                                        ui.close();
                                    }
                                }
                                if ui.button("← Download").clicked() {
                                    ctx_action = Some(("download", i));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("New directory").clicked() {
                                    ctx_mkdir = true;
                                    ui.close();
                                }
                                if ui.button("Rename").clicked() {
                                    ctx_action = Some(("rename", i));
                                    ui.close();
                                }
                                if ui.button("Chmod").clicked() {
                                    ctx_action = Some(("chmod", i));
                                    ui.close();
                                }
                                if ui.button("Delete").clicked() {
                                    ctx_action = Some(("delete", i));
                                    ui.close();
                                }
                                ui.separator();
                                if ui.button("Refresh").clicked() {
                                    ctx_refresh = true;
                                    ui.close();
                                }
                            });
                            let sz = if e.is_dir {
                                "-".to_string()
                            } else {
                                format_size(e.size)
                            };
                            ui.label(RichText::new(sz).weak().monospace());
                            ui.label(RichText::new(format_mode(e.mode)).weak().monospace());
                            ui.label(RichText::new(format_time(e.modified)).weak().monospace());
                            ui.end_row();
                        }
                    });
            });

        let dialog_open = !matches!(self.dialog, Dialog::None);
        if dialog_open {
            self.remote_drag_start = None;
        } else if self.internal_drag.is_none() {
            handle_drag_select(
                ui,
                pane_rect,
                &row_rects,
                &mut self.remote_selected,
                &mut self.local_selected,
                &mut self.remote_drag_start,
                &mut self.internal_drag,
                InternalDrag::RemoteToLocal,
            );
        }

        if let Some(col) = click_sort {
            self.toggle_sort(col);
        }

        if ctx_mkdir {
            self.dialog = Dialog::RemoteMkdir(String::new());
        } else if ctx_remote_new_file {
            self.dialog = Dialog::RemoteNewFile(String::new());
        } else if ctx_refresh {
            self.refresh_remote();
        } else if let Some((action, i)) = ctx_action {
            match action {
                "download" => self.download_selected(),
                "edit_default" => self.edit_remote_selected(None),
                "edit_builtin" => self.edit_remote_selected(Some(EditorChoice::BuiltIn)),
                "edit_system" => self.edit_remote_selected(Some(EditorChoice::System)),
                "edit_custom" => self.edit_remote_selected(Some(EditorChoice::Custom)),
                "editor_prefs" => {
                    self.dialog = Dialog::EditorPrefs(self.custom_editor.clone());
                }
                "rename" => {
                    if let Some(e) = self.remote_entries.get(i) {
                        self.dialog = Dialog::RemoteRename {
                            from: join_remote(&self.remote_dir, &e.name),
                            name: e.name.clone(),
                        };
                    }
                }
                "chmod" => {
                    if let Some(e) = self.remote_entries.get(i) {
                        self.dialog = Dialog::RemoteChmod {
                            path: join_remote(&self.remote_dir, &e.name),
                            mode: e
                                .mode
                                .map(|m| format!("{:o}", m & 0o7777))
                                .unwrap_or_else(|| "644".to_string()),
                        };
                    }
                }
                "delete" => {
                    if let Some(e) = self.remote_entries.get(i) {
                        self.dialog = Dialog::RemoteDelete {
                            path: join_remote(&self.remote_dir, &e.name),
                            is_dir: e.is_dir,
                            name: e.name.clone(),
                        };
                    }
                }
                _ => {}
            }
        } else if let Some(path) = open_dir {
            let name = crate::models::remote_file_name(&path).to_string();
            let _ = self.cmd_tx.send(RemoteCmd::List(path));
            if self.sync_browse {
                let candidate = self.local_dir.join(name);
                if candidate.is_dir() {
                    self.local_dir = candidate;
                    self.refresh_local();
                }
            }
        } else if do_edit {
            self.edit_remote_selected(None);
        }
    }

    fn render_bottom_bar(&mut self, ui: &mut egui::Ui) {
        if self.queue_open {
            ui.horizontal(|ui| {
                ui.label(RichText::new("TRANSFER QUEUE").strong().small());
                if ui.small_button("Clear finished").clicked() {
                    self.transfers
                        .retain(|t| matches!(t.status, TransferStatus::Running));
                }
                if ui.small_button("Hide").clicked() {
                    self.queue_open = false;
                }
            });
            ui.separator();
            if self.transfers.is_empty() {
                ui.label(RichText::new("Queue is empty").weak().small());
            } else {
                egui::ScrollArea::vertical()
                    .id_salt("queue_scroll")
                    .max_height(110.0)
                    .show(ui, |ui| {
                        for t in self.transfers.iter().rev() {
                            ui.horizontal(|ui| {
                                let arrow = match t.direction {
                                    TransferDir::Upload => "↑",
                                    TransferDir::Download => "↓",
                                };
                                let frac = if t.total > 0 {
                                    (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
                                } else if matches!(t.status, TransferStatus::Done) {
                                    1.0
                                } else {
                                    0.0
                                };
                                let (st_txt, col) = match &t.status {
                                    TransferStatus::Running => (
                                        format!("{}/{}", format_size(t.done), format_size(t.total)),
                                        Color32::from_gray(200),
                                    ),
                                    TransferStatus::Done => {
                                        ("Done".to_string(), Color32::from_rgb(120, 215, 140))
                                    }
                                    TransferStatus::Error(e) => {
                                        (e.clone(), Color32::from_rgb(235, 95, 95))
                                    }
                                };
                                ui.label(RichText::new(format!("{arrow} {}", t.label)).small());
                                ui.add(egui::ProgressBar::new(frac).desired_width(120.0));
                                ui.label(RichText::new(st_txt).small().color(col));
                            });
                        }
                    });
            }
            ui.separator();
        }

        ui.horizontal(|ui| {
            let col = if self.status_error {
                Color32::from_rgb(235, 95, 95)
            } else {
                Color32::from_gray(175)
            };
            ui.label(RichText::new(&self.status).color(col).small());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let active = self
                    .transfers
                    .iter()
                    .filter(|t| matches!(t.status, TransferStatus::Running))
                    .count();
                let qlabel = if active > 0 {
                    format!("Queue ({active} active)")
                } else {
                    format!("Queue ({})", self.transfers.len())
                };
                if ui.small_button(qlabel).clicked() {
                    self.queue_open = !self.queue_open;
                }

                if let Some(t) = self
                    .transfers
                    .iter()
                    .rev()
                    .find(|x| matches!(x.status, TransferStatus::Running))
                    .or_else(|| self.transfers.last())
                {
                    let frac = if t.total > 0 {
                        (t.done as f32 / t.total as f32).clamp(0.0, 1.0)
                    } else if matches!(t.status, TransferStatus::Done) {
                        1.0
                    } else {
                        0.0
                    };
                    let arrow = match t.direction {
                        TransferDir::Upload => "↑",
                        TransferDir::Download => "↓",
                    };
                    let text = match &t.status {
                        TransferStatus::Running => format!(
                            "{arrow} {} {}/{}",
                            t.label,
                            format_size(t.done),
                            format_size(t.total)
                        ),
                        TransferStatus::Done => format!("✓ {arrow} {}", t.label),
                        TransferStatus::Error(e) => format!("✗ {}: {e}", t.label),
                    };
                    ui.add(
                        egui::ProgressBar::new(frac)
                            .desired_width(220.0)
                            .text(text),
                    );
                }
            });
        });
    }

    fn render_dialogs(&mut self, ctx: &egui::Context) {
        let mut close = false;

        if !matches!(self.dialog, Dialog::None) && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            close = true;
        }

        match &mut self.dialog {
            Dialog::None => {}
            Dialog::Help => {
                let mut open = true;
                egui::Window::new("Help & Keybinds")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .default_width(380.0)
                    .show(ctx, |ui| {
                        egui::Grid::new("help_grid")
                            .num_columns(2)
                            .spacing([18.0, 6.0])
                            .show(ui, |ui| {
                                ui.label(RichText::new("Double-click dir").strong());
                                ui.label("Open directory");
                                ui.end_row();
                                ui.label(RichText::new("Double-click file").strong());
                                ui.label("Upload (local) / Edit (remote)");
                                ui.end_row();
                                ui.label(RichText::new("Right-click").strong());
                                ui.label("File / folder actions & editor menu");
                                ui.end_row();
                                ui.label(RichText::new("Drag box").strong());
                                ui.label("Multi-select files & folders");
                                ui.end_row();
                                ui.label(RichText::new("Ctrl + Click").strong());
                                ui.label("Toggle single item selection");
                                ui.end_row();
                                ui.label(RichText::new("Click outside").strong());
                                ui.label("Clear selection");
                                ui.end_row();
                                ui.label(RichText::new("Drag & Drop").strong());
                                ui.label("Drop OS files into app to upload");
                                ui.end_row();
                                ui.label(RichText::new("F5").strong());
                                ui.label("Refresh local & remote panes");
                                ui.end_row();
                                ui.label(RichText::new("Ctrl + S").strong());
                                ui.label("Save & upload in built-in editor");
                                ui.end_row();
                                ui.label(RichText::new("Enter (path bar)").strong());
                                ui.label("Navigate to path");
                                ui.end_row();
                            });
                    });
                if !open {
                    close = true;
                }
            }
            Dialog::SessionExpired(reason) => {
                let mut open = true;
                let mut reconnect = false;
                egui::Window::new("Session Expired")
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        ui.label("A munkamenet lejárt vagy megszakadt.");
                        ui.add_space(4.0);
                        ui.label(RichText::new(reason.as_str()).weak().small());
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .add_enabled(
                                    self.last_site.is_some(),
                                    egui::Button::new("Reconnect"),
                                )
                                .clicked()
                            {
                                reconnect = true;
                                close = true;
                            }
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                        });
                    });
                if reconnect {
                    if let Some(site) = self.last_site.clone() {
                        self.connect_site(site);
                    }
                }
                if !open {
                    close = true;
                }
            }
            Dialog::EditorPrefs(cmd) => {
                let mut open = true;
                let mut save_it = false;
                egui::Window::new("Editor Settings")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .default_width(380.0)
                    .show(ctx, |ui| {
                        ui.label(RichText::new("Default editor:").strong());
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::System,
                            "System (Linux default: xdg-open / text editor)",
                        );
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::BuiltIn,
                            "Built-in dark text editor (Ctrl+S)",
                        );
                        ui.radio_value(
                            &mut self.editor_choice,
                            EditorChoice::Custom,
                            "Custom program",
                        );
                        ui.add_space(6.0);
                        ui.label("Custom command / binary (e.g. code, zed, kate, gedit):");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(cmd)
                                    .hint_text("code")
                                    .desired_width(240.0),
                            );
                            if ui.small_button("Browse...").clicked() {
                                if let Some(f) = rfd::FileDialog::new().pick_file() {
                                    *cmd = f.to_string_lossy().to_string();
                                    self.editor_choice = EditorChoice::Custom;
                                }
                            }
                        });
                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                save_it = true;
                                close = true;
                            }
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                        });
                    });
                if save_it {
                    self.custom_editor = cmd.trim().to_string();
                    let label = match self.editor_choice {
                        EditorChoice::System => "System",
                        EditorChoice::BuiltIn => "Built-in",
                        EditorChoice::Custom => self.custom_editor.as_str(),
                    };
                    self.set_status(format!("Default editor: {label}"), false);
                }
                if !open {
                    close = true;
                }
            }
            Dialog::EditSite { idx, draft } => {
                let mut open = true;
                let mut save_it = false;
                egui::Window::new("Edit Site")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        egui::Grid::new("edit_site_grid")
                            .num_columns(2)
                            .spacing([10.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Name");
                                ui.text_edit_singleline(&mut draft.name);
                                ui.end_row();
                                ui.label("Protocol");
                                let prev = draft.protocol;
                                egui::ComboBox::from_id_salt("edit_site_proto")
                                    .selected_text(draft.protocol.label())
                                    .show_ui(ui, |ui| {
                                        for p in Protocol::ALL {
                                            ui.selectable_value(&mut draft.protocol, p, p.label());
                                        }
                                    });
                                if prev != draft.protocol && draft.port == prev.default_port() {
                                    draft.port = draft.protocol.default_port();
                                }
                                ui.end_row();
                                ui.label("Host");
                                ui.text_edit_singleline(&mut draft.host);
                                ui.end_row();
                                ui.label("Port");
                                let mut p = draft.port.to_string();
                                if ui.text_edit_singleline(&mut p).changed() {
                                    if let Ok(v) = p.parse::<u16>() {
                                        draft.port = v;
                                    }
                                }
                                ui.end_row();
                                ui.label("User");
                                ui.text_edit_singleline(&mut draft.username);
                                ui.end_row();
                                ui.label("Password");
                                ui.add(egui::TextEdit::singleline(&mut draft.password).password(true));
                                ui.end_row();
                                if draft.protocol.is_ssh() {
                                    ui.label("SSH Key");
                                    ui.horizontal(|ui| {
                                        ui.add(
                                            egui::TextEdit::singleline(&mut draft.key_path)
                                                .desired_width(150.0),
                                        );
                                        if ui.small_button("...").clicked() {
                                            if let Some(f) = rfd::FileDialog::new().pick_file() {
                                                draft.key_path = f.to_string_lossy().to_string();
                                            }
                                        }
                                    });
                                    ui.end_row();
                                    ui.label("Passphrase");
                                    ui.add(
                                        egui::TextEdit::singleline(&mut draft.key_passphrase)
                                            .password(true),
                                    );
                                    ui.end_row();
                                }
                                ui.label("Remote Dir");
                                ui.text_edit_singleline(&mut draft.remote_path);
                                ui.end_row();
                            });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                save_it = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if save_it {
                    if let Some(slot) = self.sites.get_mut(*idx) {
                        *slot = draft.clone();
                        let _ = storage::save_sites(&self.sites);
                        self.set_status("Updated saved site", false);
                    }
                }
                if !open {
                    close = true;
                }
            }
            Dialog::RenameSite { idx, name } => {
                let mut open = true;
                let mut save_it = false;
                egui::Window::new("Display Name")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(name)
                                .hint_text("e.g. MC Server")
                                .desired_width(220.0),
                        );
                        if resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                            save_it = true;
                            close = true;
                        }
                        ui.add_space(4.0);
                        ui.horizontal(|ui| {
                            if ui.button("Save").clicked() {
                                save_it = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if save_it {
                    if let Some(slot) = self.sites.get_mut(*idx) {
                        slot.name = name.trim().to_string();
                        let _ = storage::save_sites(&self.sites);
                        self.set_status("Updated display name", false);
                    }
                }
                if !open {
                    close = true;
                }
            }
            Dialog::Editor {
                remote_path,
                local_path,
                content,
                dirty,
            } => {
                let mut open = true;
                let mut save_now = false;
                let title = if *dirty {
                    format!("* {} — Editor", remote_path)
                } else {
                    format!("{} — Editor", remote_path)
                };
                egui::Window::new(title)
                    .id(egui::Id::unique("builtin_editor_win"))
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .open(&mut open)
                    .collapsible(false)
                    .resizable(true)
                    .default_size(Vec2::new(780.0, 520.0))
                    .show(ctx, |ui| {
                        ui.horizontal(|ui| {
                            if ui.button("Save (Ctrl+S)").clicked() {
                                save_now = true;
                            }
                            if ui.button("Close").clicked() {
                                close = true;
                            }
                            ui.label(RichText::new(remote_path.as_str()).weak().small());
                        });
                        if ctx.input(|i| i.modifiers.ctrl && i.key_pressed(egui::Key::S)) {
                            save_now = true;
                        }
                        ui.separator();
                        egui::ScrollArea::vertical()
                            .id_salt("builtin_editor_scroll")
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let resp = ui.add_sized(
                                    ui.available_size(),
                                    egui::TextEdit::multiline(content)
                                        .code_editor()
                                        .lock_focus(true),
                                );
                                if resp.changed() {
                                    *dirty = true;
                                }
                            });
                    });
                if save_now {
                    let rp = remote_path.clone();
                    let lp = local_path.clone();
                    let len = content.len() as u64;
                    if let Err(e) = fs::write(lp.as_path(), content.as_bytes()) {
                        self.set_status(format!("Save failed: {e}"), true);
                    } else {
                        *dirty = false;
                        let id = self.next_id();
                        self.transfers.push(TransferItem {
                            id,
                            label: format!("↑ {}", rp.rsplit('/').next().unwrap_or("file")),
                            direction: TransferDir::Upload,
                            done: 0,
                            total: len,
                            status: TransferStatus::Running,
                        });
                        let _ = self.cmd_tx.send(RemoteCmd::UploadFileExact {
                            local: lp,
                            remote_path: rp.clone(),
                            transfer_id: id,
                        });
                        self.set_status(format!("Saved & uploading {rp}"), false);
                    }
                }
                if !open {
                    close = true;
                }
            }
            Dialog::RemoteNewFile(name) => {
                let mut create_name: Option<String> = None;
                egui::Window::new("New Remote File")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(name)
                                .hint_text("config.yml")
                                .desired_width(220.0),
                        );
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if (ui.button("Create").clicked() || enter) && !name.trim().is_empty() {
                                create_name = Some(name.trim().to_string());
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if let Some(fname) = create_name {
                    let remote_path = join_remote(&self.remote_dir, &fname);
                    let tmp = self.watcher.temp_path_for(&remote_path);
                    let _ = fs::write(&tmp, b"");
                    let id = self.next_id();
                    self.transfers.push(TransferItem {
                        id,
                        label: fname,
                        direction: TransferDir::Upload,
                        done: 0,
                        total: 0,
                        status: TransferStatus::Running,
                    });
                    let _ = self.cmd_tx.send(RemoteCmd::UploadFileExact {
                        local: tmp,
                        remote_path,
                        transfer_id: id,
                    });
                }
            }
            Dialog::LocalNewFile(name) => {
                let mut created = false;
                egui::Window::new("New Local File")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        let resp = ui.add(
                            egui::TextEdit::singleline(name)
                                .hint_text("notes.txt")
                                .desired_width(220.0),
                        );
                        let enter = resp.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                        ui.horizontal(|ui| {
                            if (ui.button("Create").clicked() || enter) && !name.trim().is_empty() {
                                let _ = fs::write(self.local_dir.join(name.trim()), b"");
                                created = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if created {
                    self.refresh_local();
                }
            }
            Dialog::RemoteMkdir(name) => {
                egui::Window::new("New Remote Directory")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.text_edit_singleline(name);
                        ui.horizontal(|ui| {
                            if ui.button("Create").clicked() && !name.trim().is_empty() {
                                let path = join_remote(&self.remote_dir, name.trim());
                                let _ = self.cmd_tx.send(RemoteCmd::Mkdir(path));
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
            }
            Dialog::RemoteRename { from, name } => {
                egui::Window::new("Rename Remote")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.text_edit_singleline(name);
                        ui.horizontal(|ui| {
                            if ui.button("OK").clicked() && !name.trim().is_empty() {
                                let to = join_remote(&parent_remote(from), name.trim());
                                let _ = self.cmd_tx.send(RemoteCmd::Rename {
                                    from: from.clone(),
                                    to,
                                });
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
            }
            Dialog::RemoteChmod { path, mode } => {
                egui::Window::new("Chmod (octal)")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.label(path.as_str());
                        ui.text_edit_singleline(mode);
                        ui.horizontal(|ui| {
                            if ui.button("Apply").clicked() {
                                if let Ok(m) = u32::from_str_radix(mode.trim(), 8) {
                                    let _ = self.cmd_tx.send(RemoteCmd::Chmod {
                                        path: path.clone(),
                                        mode: m,
                                    });
                                    close = true;
                                }
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
            }
            Dialog::RemoteDelete { path, is_dir, name } => {
                let mut do_del = false;
                egui::Window::new("Delete Remote")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.label(format!("Delete '{name}'?"));
                        ui.horizontal(|ui| {
                            if ui.button("Delete").clicked() {
                                do_del = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if do_del {
                    if self.remote_selected.len() > 1 {
                        let indices: Vec<usize> = self.remote_selected.iter().copied().collect();
                        for idx in indices {
                            if let Some(e) = self.remote_entries.get(idx) {
                                let _ = self.cmd_tx.send(RemoteCmd::Delete {
                                    path: join_remote(&self.remote_dir, &e.name),
                                    is_dir: e.is_dir,
                                });
                            }
                        }
                    } else {
                        let _ = self.cmd_tx.send(RemoteCmd::Delete {
                            path: path.clone(),
                            is_dir: *is_dir,
                        });
                    }
                }
            }
            Dialog::LocalMkdir(name) => {
                let mut created = false;
                egui::Window::new("New Local Directory")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.text_edit_singleline(name);
                        ui.horizontal(|ui| {
                            if ui.button("Create").clicked() && !name.trim().is_empty() {
                                let _ = fs::create_dir_all(self.local_dir.join(name.trim()));
                                created = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if created {
                    self.refresh_local();
                }
            }
            Dialog::LocalRename { from, name } => {
                let mut renamed = false;
                egui::Window::new("Rename Local")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.text_edit_singleline(name);
                        ui.horizontal(|ui| {
                            if ui.button("OK").clicked() && !name.trim().is_empty() {
                                if let Some(parent) = from.parent() {
                                    let _ = fs::rename(from.as_path(), parent.join(name.trim()));
                                }
                                renamed = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if renamed {
                    self.refresh_local();
                }
            }
            Dialog::LocalDelete { path, name } => {
                let mut deleted = false;
                egui::Window::new("Delete Local")
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .collapsible(false)
                    .resizable(false)
                    .show(ctx, |ui| {
                        ui.label(format!("Delete '{name}'?"));
                        ui.horizontal(|ui| {
                            if ui.button("Delete").clicked() {
                                if self.local_selected.len() > 1 {
                                    let indices: Vec<usize> =
                                        self.local_selected.iter().copied().collect();
                                    for idx in indices {
                                        if let Some(e) = self.local_entries.get(idx) {
                                            let p = self.local_dir.join(&e.name);
                                            if p.is_dir() {
                                                let _ = fs::remove_dir_all(&p);
                                            } else {
                                                let _ = fs::remove_file(&p);
                                            }
                                        }
                                    }
                                } else if path.is_dir() {
                                    let _ = fs::remove_dir_all(path.as_path());
                                } else {
                                    let _ = fs::remove_file(path.as_path());
                                }
                                deleted = true;
                                close = true;
                            }
                            if ui.button("Cancel").clicked() {
                                close = true;
                            }
                        });
                    });
                if deleted {
                    self.refresh_local();
                }
            }
        }

        if close {
            self.dialog = Dialog::None;
        }
    }
}

fn handle_drag_select(
    ui: &egui::Ui,
    pane_rect: egui::Rect,
    row_rects: &[(usize, egui::Rect, egui::Rect)],
    selected: &mut HashSet<usize>,
    other_selected: &mut HashSet<usize>,
    drag_start: &mut Option<egui::Pos2>,
    internal_drag: &mut Option<InternalDrag>,
    drag_kind: InternalDrag,
) {
    let (primary_pressed, primary_down, pos, ctrl) = ui.input(|i| {
        (
            i.pointer.primary_pressed(),
            i.pointer.primary_down(),
            i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()),
            i.modifiers.ctrl || i.modifiers.command,
        )
    });

    if primary_pressed {
        if let Some(p) = pos {
            if pane_rect.contains(p) {
                if let Some(&(idx, _, _)) = row_rects.iter().find(|&&(_, _, tr)| tr.contains(p)) {
                    if !selected.contains(&idx) && !ctrl {
                        other_selected.clear();
                        selected.clear();
                        selected.insert(idx);
                    }
                    *internal_drag = Some(drag_kind);
                    *drag_start = None;
                } else {
                    *drag_start = Some(p);
                    if !ctrl {
                        selected.clear();
                        other_selected.clear();
                    }
                }
            }
        }
    }

    if let Some(start) = *drag_start {
        if primary_down {
            if let Some(cur) = pos {
                if (cur - start).length() > 6.0 {
                    let sel_rect = egui::Rect::from_two_pos(start, cur).intersect(pane_rect);
                    let painter = ui.painter();
                    painter.rect_filled(
                        sel_rect,
                        2.0,
                        Color32::from_rgba_unmultiplied(160, 165, 175, 42),
                    );
                    painter.rect_stroke(
                        sel_rect,
                        2.0,
                        Stroke::new(1.0, Color32::from_rgba_unmultiplied(185, 190, 200, 140)),
                        egui::StrokeKind::Inside,
                    );
                    other_selected.clear();
                    selected.clear();
                    for &(idx, r, _) in row_rects {
                        if r.intersects(sel_rect) {
                            selected.insert(idx);
                        }
                    }
                }
            }
        } else {
            *drag_start = None;
        }
    }
}

enum NavIcon {
    Up,
    Refresh,
    Home,
}

fn icon_button(ui: &mut egui::Ui, enabled: bool, icon: NavIcon, tooltip: &str) -> egui::Response {
    let size = Vec2::new(26.0, 22.0);
    let sense = if enabled {
        egui::Sense::click()
    } else {
        egui::Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);
    let bg = if !enabled {
        Color32::from_rgb(24, 24, 24)
    } else if resp.is_pointer_button_down_on() {
        Color32::from_rgb(56, 56, 56)
    } else if resp.hovered() {
        Color32::from_rgb(44, 44, 44)
    } else {
        Color32::from_rgb(32, 32, 32)
    };
    let fg = if enabled {
        if resp.hovered() {
            Color32::from_rgb(240, 240, 240)
        } else {
            Color32::from_rgb(200, 200, 205)
        }
    } else {
        Color32::from_rgb(85, 85, 90)
    };
    let p = ui.painter();
    p.rect_filled(rect, 4.0, bg);
    p.rect_stroke(
        rect,
        4.0,
        Stroke::new(1.0, Color32::from_rgb(52, 52, 52)),
        egui::StrokeKind::Inside,
    );
    let c = rect.center();
    let s = Stroke::new(1.6, fg);
    match icon {
        NavIcon::Up => {
            p.line_segment([egui::pos2(c.x, c.y + 5.0), egui::pos2(c.x, c.y - 4.5)], s);
            p.line_segment([egui::pos2(c.x - 4.0, c.y - 0.5), egui::pos2(c.x, c.y - 4.8)], s);
            p.line_segment([egui::pos2(c.x + 4.0, c.y - 0.5), egui::pos2(c.x, c.y - 4.8)], s);
        }
        NavIcon::Refresh => {
            let r = 4.8;
            let n = 20;
            let start = -0.55_f32;
            let end = start + std::f32::consts::TAU * 0.78;
            let mut pts = Vec::with_capacity(n + 1);
            for i in 0..=n {
                let a = start + (i as f32 / n as f32) * (end - start);
                pts.push(egui::pos2(c.x + r * a.cos(), c.y + r * a.sin()));
            }
            p.add(egui::Shape::line(pts, s));
            let tip = egui::pos2(c.x + r * start.cos(), c.y + r * start.sin());
            let dir = Vec2::new(-start.sin(), start.cos());
            let nrm = Vec2::new(start.cos(), start.sin());
            let tri = vec![
                tip + dir * 2.2,
                tip - dir * 2.4 + nrm * 2.6,
                tip - dir * 2.4 - nrm * 2.6,
            ];
            p.add(egui::Shape::convex_polygon(tri, fg, Stroke::NONE));
        }
        NavIcon::Home => {
            p.line_segment([egui::pos2(c.x - 5.2, c.y + 0.2), egui::pos2(c.x, c.y - 4.8)], s);
            p.line_segment([egui::pos2(c.x + 5.2, c.y + 0.2), egui::pos2(c.x, c.y - 4.8)], s);
            p.line_segment([egui::pos2(c.x - 3.6, c.y - 0.2), egui::pos2(c.x - 3.6, c.y + 4.8)], s);
            p.line_segment([egui::pos2(c.x + 3.6, c.y - 0.2), egui::pos2(c.x + 3.6, c.y + 4.8)], s);
            p.line_segment([egui::pos2(c.x - 3.6, c.y + 4.8), egui::pos2(c.x + 3.6, c.y + 4.8)], s);
        }
    }
    resp.on_hover_text(tooltip)
}

fn draw_entry_icon(ui: &mut egui::Ui, is_dir: bool, name: &str) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(16.0, 14.0), egui::Sense::hover());
    let p = ui.painter();
    if is_dir {
        let color = Color32::from_rgb(96, 165, 250);
        let tab = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 1.0, rect.top() + 2.0),
            Vec2::new(6.0, 3.0),
        );
        let body = egui::Rect::from_min_size(
            egui::pos2(rect.left() + 1.0, rect.top() + 4.0),
            Vec2::new(13.0, 8.5),
        );
        p.rect_filled(tab, 1.0, color);
        p.rect_filled(body, 1.8, color);
    } else {
        let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
        let accent = match ext.as_str() {
            "yml" | "yaml" | "json" | "toml" | "ini" | "cfg" | "properties" => {
                Color32::from_rgb(224, 175, 104)
            }
            "db" | "sqlite" | "sqlite3" | "db-shm" | "db-wal" => {
                Color32::from_rgb(176, 130, 214)
            }
            "jar" | "zip" | "tar" | "gz" | "xz" | "7z" => Color32::from_rgb(220, 125, 95),
            "sh" | "py" | "rs" | "js" | "ts" | "php" | "html" | "css" => {
                Color32::from_rgb(120, 195, 140)
            }
            _ => Color32::from_rgb(150, 150, 156),
        };
        let l = rect.left() + 2.5;
        let r = rect.left() + 13.0;
        let t = rect.top() + 1.0;
        let b = rect.top() + 13.0;
        let f = 3.5;
        let outline = vec![
            egui::pos2(l, t),
            egui::pos2(r - f, t),
            egui::pos2(r, t + f),
            egui::pos2(r, b),
            egui::pos2(l, b),
        ];
        p.add(egui::Shape::convex_polygon(
            outline.clone(),
            Color32::from_rgb(30, 30, 32),
            Stroke::new(1.1, accent),
        ));
        p.line_segment(
            [egui::pos2(r - f, t), egui::pos2(r - f, t + f)],
            Stroke::new(1.0, accent),
        );
        p.line_segment(
            [egui::pos2(r - f, t + f), egui::pos2(r, t + f)],
            Stroke::new(1.0, accent),
        );
    }
}

impl eframe::App for RustScpApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.drain_events();
        self.poll_watcher();

        if let Some(started) = self.connected_at {
            if started.elapsed().as_secs() >= 600 {
                self.connected_at = None;
                self.connected_label = None;
                self.watcher.clear();
                let _ = self.cmd_tx.send(RemoteCmd::Disconnect);
                self.dialog =
                    Dialog::SessionExpired("10 perces munkamenet lejárt".to_string());
                self.set_status("Session expired (10 min limit)", true);
            }
        }

        let ctx = ui.ctx().clone();
        if self.connecting
            || !self.watcher.is_empty()
            || self
                .transfers
                .iter()
                .any(|t| matches!(t.status, TransferStatus::Running))
        {
            ctx.request_repaint_after(std::time::Duration::from_millis(120));
        }

        egui::Panel::top("top_bar")
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(16, 16, 16))
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| {
                self.render_top_bar(ui);
            });

        egui::Panel::bottom("bottom_bar")
            .frame(
                egui::Frame::side_top_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(16, 16, 16))
                    .inner_margin(egui::Margin::symmetric(10, 5)),
            )
            .show(ui, |ui| {
                self.render_bottom_bar(ui);
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::central_panel(&ctx.global_style())
                    .fill(Color32::from_rgb(20, 20, 20))
                    .inner_margin(egui::Margin::symmetric(10, 8)),
            )
            .show(ui, |ui| {
                let total = ui.available_rect_before_wrap();
                let gap = 10.0;
                let sep_x = (total.left() + total.width() * self.split_ratio)
                    .clamp(total.left() + 180.0, total.right() - 180.0);
                let handle_rect = egui::Rect::from_center_size(
                    egui::pos2(sep_x, total.center().y),
                    Vec2::new(gap, total.height()),
                );
                let handle_resp = ui.interact(
                    handle_rect,
                    ui.scope_id().with("split_handle"),
                    egui::Sense::drag(),
                );
                if handle_resp.hovered() || handle_resp.dragged() {
                    ctx.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
                }
                if handle_resp.dragged() && total.width() > 0.0 {
                    let delta = handle_resp.drag_delta().x;
                    self.split_ratio =
                        (self.split_ratio + delta / total.width()).clamp(0.18, 0.82);
                }

                let left_rect = egui::Rect::from_min_max(
                    total.min,
                    egui::pos2(sep_x - gap * 0.5, total.bottom()),
                );
                let right_rect = egui::Rect::from_min_max(
                    egui::pos2(sep_x + gap * 0.5, total.top()),
                    total.max,
                );
                self.local_pane_rect = left_rect;
                self.remote_pane_rect = right_rect;

                let line_col = if handle_resp.hovered() || handle_resp.dragged() {
                    Color32::from_rgb(120, 120, 130)
                } else {
                    Color32::from_rgb(48, 48, 48)
                };
                ui.painter().line_segment(
                    [egui::pos2(sep_x, total.top()), egui::pos2(sep_x, total.bottom())],
                    Stroke::new(1.0, line_col),
                );

                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(left_rect).id_salt("local_pane"),
                    |ui| self.render_local_pane(ui),
                );
                ui.scope_builder(
                    egui::UiBuilder::new().max_rect(right_rect).id_salt("remote_pane"),
                    |ui| self.render_remote_pane(ui),
                );
            });

        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .collect()
        });
        if !dropped.is_empty() {
            self.upload_paths(dropped);
        }

        if ctx.input(|i| i.key_pressed(egui::Key::F5)) {
            self.refresh_local();
            self.refresh_remote();
        }

        if matches!(self.dialog, Dialog::None)
            && !ctx.egui_wants_keyboard_input()
            && ctx.input(|i| i.key_pressed(egui::Key::Delete))
        {
            if let Some(&idx) = self.remote_selected.iter().next() {
                if let Some(e) = self.remote_entries.get(idx) {
                    let count = self.remote_selected.len();
                    let label = if count > 1 {
                        format!("{count} selected items")
                    } else {
                        e.name.clone()
                    };
                    self.dialog = Dialog::RemoteDelete {
                        path: join_remote(&self.remote_dir, &e.name),
                        is_dir: e.is_dir,
                        name: label,
                    };
                }
            } else if let Some(&idx) = self.local_selected.iter().next() {
                if let Some(e) = self.local_entries.get(idx) {
                    let count = self.local_selected.len();
                    let label = if count > 1 {
                        format!("{count} selected items")
                    } else {
                        e.name.clone()
                    };
                    self.dialog = Dialog::LocalDelete {
                        path: self.local_dir.join(&e.name),
                        name: label,
                    };
                }
            }
        }

        if let Some(drag) = self.internal_drag {
            let (down, pos) = ctx.input(|i| {
                (
                    i.pointer.primary_down(),
                    i.pointer.interact_pos().or_else(|| i.pointer.latest_pos()),
                )
            });
            let (target_rect, count, arrow) = match drag {
                InternalDrag::LocalToRemote => (
                    self.remote_pane_rect,
                    self.local_selected.len(),
                    "→",
                ),
                InternalDrag::RemoteToLocal => (
                    self.local_pane_rect,
                    self.remote_selected.len(),
                    "←",
                ),
            };
            if let Some(p) = pos {
                if self.internal_drag_origin.is_none() {
                    self.internal_drag_origin = Some(p);
                }
                if down {
                    if let Some(o) = self.internal_drag_origin {
                        if (p - o).length() > 6.0 {
                            self.internal_drag_active = true;
                        }
                    }
                }
                let dragged_far = self.internal_drag_active;
                let up_target = match drag {
                    InternalDrag::LocalToRemote if self.local_up_rect.contains(p) => Some("up_local"),
                    InternalDrag::RemoteToLocal if self.remote_up_rect.contains(p) => Some("up_remote"),
                    _ => None,
                };
                let same_folder = match drag {
                    InternalDrag::LocalToRemote => self
                        .local_folder_rects
                        .iter()
                        .find(|(_, r)| r.contains(p))
                        .map(|(n, r)| ("local_dir", n.clone(), *r)),
                    InternalDrag::RemoteToLocal => self
                        .remote_folder_rects
                        .iter()
                        .find(|(_, r)| r.contains(p))
                        .map(|(n, r)| ("remote_dir", n.clone(), *r)),
                };
                let cross_folder = match drag {
                    InternalDrag::LocalToRemote => self
                        .remote_folder_rects
                        .iter()
                        .find(|(_, r)| r.contains(p))
                        .map(|(n, r)| ("up_into_remote", n.clone(), *r)),
                    InternalDrag::RemoteToLocal => self
                        .local_folder_rects
                        .iter()
                        .find(|(_, r)| r.contains(p))
                        .map(|(n, r)| ("dl_into_local", n.clone(), *r)),
                };
                let folder_target = cross_folder.or(same_folder);

                if down && dragged_far {
                    ctx.set_cursor_icon(egui::CursorIcon::Grabbing);
                    let painter = ctx.layer_painter(egui::LayerId::new(
                        egui::Order::Tooltip,
                        egui::Id::unique("internal_drop"),
                    ));
                    if up_target.is_some() {
                        let r = match drag {
                            InternalDrag::LocalToRemote => self.local_up_rect,
                            InternalDrag::RemoteToLocal => self.remote_up_rect,
                        };
                        painter.rect_stroke(
                            r.expand(2.0),
                            4.0,
                            Stroke::new(2.0, Color32::from_rgb(247, 76, 0)),
                            egui::StrokeKind::Inside,
                        );
                    } else if let Some((_, _, r)) = &folder_target {
                        painter.rect_stroke(
                            *r,
                            3.0,
                            Stroke::new(1.5, Color32::from_rgb(247, 76, 0)),
                            egui::StrokeKind::Inside,
                        );
                    } else if target_rect.contains(p) {
                        painter.rect_filled(
                            target_rect,
                            4.0,
                            Color32::from_rgba_unmultiplied(247, 76, 0, 22),
                        );
                        painter.rect_stroke(
                            target_rect.shrink(2.0),
                            4.0,
                            Stroke::new(2.0, Color32::from_rgb(247, 76, 0)),
                            egui::StrokeKind::Inside,
                        );
                    }
                    let txt = if up_target.is_some() {
                        "Move to ↑".to_string()
                    } else if let Some((kind, name, _)) = &folder_target {
                        match *kind {
                            "up_into_remote" => format!("Upload → {name}"),
                            "dl_into_local" => format!("Download → {name}"),
                            _ => format!("Move → {name}"),
                        }
                    } else if count == 1 {
                        format!("1 item {arrow}")
                    } else {
                        format!("{count} items {arrow}")
                    };
                    let badge = egui::Rect::from_min_size(
                        p + Vec2::new(12.0, -24.0),
                        Vec2::new((txt.len() as f32 * 7.2 + 18.0).max(76.0), 22.0),
                    );
                    painter.rect_filled(badge, 4.0, Color32::from_rgb(38, 38, 42));
                    painter.rect_stroke(
                        badge,
                        4.0,
                        Stroke::new(1.0, Color32::from_rgb(247, 76, 0)),
                        egui::StrokeKind::Inside,
                    );
                    painter.text(
                        badge.center(),
                        egui::Align2::CENTER_CENTER,
                        txt,
                        egui::FontId::proportional(12.0),
                        Color32::WHITE,
                    );
                }
                if !down {
                    if dragged_far {
                        if let Some("up_local") = up_target {
                            if let Some(parent) = self.local_dir.parent().map(|x| x.to_path_buf()) {
                                self.move_local_selected(&parent);
                            }
                        } else if let Some("up_remote") = up_target {
                            let parent = parent_remote(&self.remote_dir);
                            self.move_remote_selected(&parent);
                        } else if let Some((kind, name, _)) = folder_target {
                            match kind {
                                "local_dir" => {
                                    let dest = self.local_dir.join(name);
                                    self.move_local_selected(&dest);
                                }
                                "remote_dir" => {
                                    let dest = join_remote(&self.remote_dir, &name);
                                    self.move_remote_selected(&dest);
                                }
                                "up_into_remote" => {
                                    let dest = join_remote(&self.remote_dir, &name);
                                    self.upload_selected_to(&dest);
                                }
                                "dl_into_local" => {
                                    let dest = self.local_dir.join(name);
                                    self.download_selected_to(&dest);
                                }
                                _ => {}
                            }
                        } else if target_rect.contains(p) {
                            match drag {
                                InternalDrag::LocalToRemote => self.upload_selected(),
                                InternalDrag::RemoteToLocal => self.download_selected(),
                            }
                        }
                    }
                    self.internal_drag = None;
                    self.internal_drag_origin = None;
                    self.internal_drag_active = false;
                }
            } else if !down {
                self.internal_drag = None;
                self.internal_drag_origin = None;
                self.internal_drag_active = false;
            }
        }

        let hovering_files = ctx.input(|i| !i.raw.hovered_files.is_empty());
        if hovering_files {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(
                egui::Order::Foreground,
                egui::Id::unique("drop_overlay"),
            ));
            painter.rect_filled(
                screen,
                0.0,
                Color32::from_rgba_unmultiplied(20, 20, 20, 175),
            );
            painter.rect_stroke(
                screen.shrink(14.0),
                8.0,
                Stroke::new(2.0, Color32::from_rgb(247, 76, 0)),
                egui::StrokeKind::Inside,
            );
            painter.text(
                screen.center(),
                egui::Align2::CENTER_CENTER,
                format!("Drop files to upload → {}", self.remote_dir),
                egui::FontId::proportional(18.0),
                Color32::WHITE,
            );
        }

        self.render_dialogs(&ctx);
    }
}

fn spawn_custom_editor(cmd: &str, path: &Path) -> std::io::Result<()> {
    let mut parts = cmd.split_whitespace();
    let Some(program) = parts.next() else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "empty command",
        ));
    };
    Command::new(program).args(parts).arg(path).spawn()?;
    Ok(())
}

fn spawn_system_editor(path: &Path) -> std::io::Result<&'static str> {
    let candidates = [
        "xdg-open",
        "gnome-text-editor",
        "kate",
        "kwrite",
        "gedit",
        "mousepad",
        "code",
    ];
    let mut last_err = None;
    for bin in candidates {
        match Command::new(bin).arg(path).spawn() {
            Ok(_) => return Ok(bin),
            Err(e) => last_err = Some(e),
        }
    }
    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "no editor found")
    }))
}

fn apply_dark_theme(ctx: &egui::Context) {
    let mut style = (*ctx.global_style()).clone();
    style.interaction.selectable_labels = false;
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = Color32::from_rgb(22, 22, 22);
    visuals.panel_fill = Color32::from_rgb(20, 20, 20);
    visuals.faint_bg_color = Color32::from_rgb(26, 26, 26);
    visuals.extreme_bg_color = Color32::from_rgb(12, 12, 12);
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(44, 44, 44));
    visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 30, 30);
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(50, 50, 50));
    visuals.widgets.hovered.bg_fill = Color32::from_rgb(42, 42, 42);
    visuals.widgets.active.bg_fill = Color32::from_rgb(52, 52, 52);
    visuals.selection.bg_fill = Color32::from_rgb(62, 62, 68);
    visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(175, 175, 185));
    style.visuals = visuals;
    ctx.set_global_style(style);
}
