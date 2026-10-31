//! Minimal cross-platform egui test app for KylinDriver (TODO-001).
//!
//! One window, one data file (`data.md`): pick a provider, connect, then
//! put/get/list/delete through the C ABI and watch the status stream.
//! Deliberately minimal — this app exists to make integration testable, not
//! to be a product UI.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};

use eframe::egui;

mod ffi;

use ffi::{
    Client, ConnectParams, Provider, StatusBridge, StatusEvent, STATUS_AUTH_REQUIRED, STATUS_ERROR,
    STATUS_IDLE, STATUS_PROGRESS, STATUS_SYNCING,
};

const DATA_FILE: &str = "data.md";
const MAX_LOG_LINES: usize = 200;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 680.0])
            .with_title("KylinDriver Test App"),
        ..Default::default()
    };
    eframe::run_native(
        "kylindriver-rust-egui",
        options,
        Box::new(|_cc| Ok(Box::new(App::new()) as Box<dyn eframe::App>)),
    )
}

struct ProviderRow {
    info: ffi::ProviderInfo,
    probe: Option<ffi::ProbeResult>,
}

struct App {
    client: Option<Client>,
    data_dir: PathBuf,
    sdk_version: u32,
    init_error: Option<String>,

    providers: Vec<ProviderRow>,
    selected: Option<usize>,

    // Connect form. The password is never written to the log.
    endpoint: String,
    username: String,
    password: String,
    redirect_url: String,
    oauth_url: Option<String>,

    provider: Option<Provider>,

    editor: String,
    list: Option<ffi::ListResult>,

    status_rx: Receiver<StatusEvent>,
    status: Option<StatusEvent>,
    status_bridge: Option<Box<StatusBridge>>,
    _status_tx: Option<mpsc::Sender<StatusEvent>>,

    log: Vec<String>,
}

impl App {
    fn new() -> Self {
        let data_dir = resolve_data_dir();
        let _ = std::fs::create_dir_all(&data_dir);

        let (tx, rx) = mpsc::channel::<StatusEvent>();
        let mut app = Self {
            client: None,
            data_dir,
            sdk_version: ffi::version(),
            init_error: None,
            providers: Vec::new(),
            selected: None,
            endpoint: String::new(),
            username: String::new(),
            password: String::new(),
            redirect_url: String::new(),
            oauth_url: None,
            provider: None,
            editor: String::new(),
            list: None,
            status_rx: rx,
            status: None,
            status_bridge: None,
            _status_tx: Some(tx.clone()),
            log: Vec::new(),
        };

        match Client::new(&app.data_dir) {
            Ok(mut client) => {
                let mut bridge = StatusBridge::new(tx);
                match client.status_subscribe(&mut bridge) {
                    Ok(()) => {
                        app.status_bridge = Some(bridge);
                        app.log("status stream subscribed");
                    }
                    Err(code) => app.log(&format!("status subscribe failed: {code}")),
                }
                app.client = Some(client);
                app.reload_providers();
            }
            Err(code) => {
                app.init_error = Some(ffi::error_message(code));
            }
        }
        app
    }

    fn log(&mut self, message: &str) {
        let stamp = wall_clock();
        self.log.push(format!("[{stamp}] {message}"));
        if self.log.len() > MAX_LOG_LINES {
            let overflow = self.log.len() - MAX_LOG_LINES;
            self.log.drain(0..overflow);
        }
    }

    fn selected_kind(&self) -> Option<String> {
        self.selected
            .and_then(|i| self.providers.get(i))
            .map(|r| r.info.kind.clone())
    }

    fn reload_providers(&mut self) {
        self.providers.clear();
        self.selected = None;
        let count = self.client.as_ref().and_then(|c| c.provider_count().ok());
        let Some(count) = count else {
            self.log("provider_count failed");
            return;
        };
        for index in 0..count {
            let row = self.client.as_ref().and_then(|c| {
                let info = c.provider_info(index).ok()?;
                let probe = c.probe(&info.kind).ok();
                Some(ProviderRow { info, probe })
            });
            match row {
                Some(row) => self.providers.push(row),
                None => self.log(&format!("provider_info({index}) failed")),
            }
        }
        self.log(&format!("provider registry loaded ({count} kinds)"));
    }

    fn drain_status(&mut self) {
        while let Ok(event) = self.status_rx.try_recv() {
            self.status = Some(event);
        }
    }

    fn connect_selected(&mut self) {
        let Some(kind) = self.selected_kind() else {
            return;
        };
        let params = ConnectParams {
            kind: kind.clone(),
            label: self
                .selected
                .and_then(|i| self.providers.get(i))
                .map(|r| r.info.display_name.clone()),
            endpoint: non_empty(&self.endpoint),
            username: non_empty(&self.username),
            password: non_empty(&self.password),
        };
        self.log(&format!(
            "connect {kind} (endpoint={}, username={})",
            params.endpoint.as_deref().unwrap_or("<none>"),
            params.username.as_deref().unwrap_or("<none>"),
        ));
        let result = self.client.as_ref().map(|client| client.connect(&params));
        match result {
            Some(Ok(provider)) => {
                // The C provider handle has no Drop — release any previous
                // connection before replacing it.
                self.disconnect_current();
                self.provider = Some(provider);
                self.log("connect ok");
            }
            Some(Err(code)) => self.log(&format!(
                "connect failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => self.log("no client"),
        }
    }

    fn disconnect_current(&mut self) {
        let Some(provider) = self.provider.take() else {
            return;
        };
        let result = self.client.as_ref().map(|c| c.disconnect(provider));
        match result {
            Some(Ok(())) => self.log("disconnected"),
            Some(Err(code)) => self.log(&format!("disconnect failed: {code}")),
            None => self.log("no client"),
        }
    }

    fn oauth_start(&mut self) {
        let Some(kind) = self.selected_kind() else {
            return;
        };
        let result = self.client.as_ref().map(|client| client.oauth_start(&kind));
        match result {
            Some(Ok(url)) => {
                self.log(&format!("oauth url issued for {kind}"));
                self.oauth_url = Some(url);
            }
            Some(Err(code)) => self.log(&format!(
                "oauth_start failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => self.log("no client"),
        }
    }

    fn oauth_complete(&mut self) {
        let redirect = self.redirect_url.trim().to_string();
        if redirect.is_empty() {
            self.log("oauth_complete: paste the redirect URL first");
            return;
        }
        let result = self
            .client
            .as_ref()
            .map(|client| client.oauth_complete(&redirect));
        match result {
            Some(Ok(())) => {
                self.log("oauth complete ok — press Connect to open the provider");
                self.oauth_url = None;
            }
            Some(Err(code)) => self.log(&format!(
                "oauth_complete failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => self.log("no client"),
        }
    }

    fn load_data(&mut self) {
        if !self.ready() {
            return;
        }
        let result = self.client.as_ref().and_then(|client| {
            self.provider
                .as_ref()
                .map(|provider| client.get(provider, DATA_FILE))
        });
        match result {
            Some(Ok(bytes)) => {
                self.editor = String::from_utf8_lossy(&bytes).into_owned();
                self.log(&format!("loaded {DATA_FILE} ({} bytes)", bytes.len()));
            }
            Some(Err(code)) => self.log(&format!(
                "get failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => {}
        }
    }

    fn save_data(&mut self) {
        if !self.ready() {
            return;
        }
        let bytes = self.editor.clone().into_bytes();
        let result = self.client.as_ref().and_then(|client| {
            self.provider
                .as_ref()
                .map(|provider| client.put(provider, DATA_FILE, &bytes))
        });
        match result {
            Some(Ok(())) => self.log(&format!("put {DATA_FILE} ({} bytes)", bytes.len())),
            Some(Err(code)) => self.log(&format!(
                "put failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => {}
        }
    }

    fn list_data(&mut self) {
        if !self.ready() {
            return;
        }
        let result = self.client.as_ref().and_then(|client| {
            self.provider
                .as_ref()
                .map(|provider| client.list(provider, ""))
        });
        match result {
            Some(Ok(list)) => {
                self.log(&format!("list ok ({} entries)", list.total));
                self.list = Some(list);
            }
            Some(Err(code)) => self.log(&format!(
                "list failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => {}
        }
    }

    fn delete_data(&mut self) {
        if !self.ready() {
            return;
        }
        let result = self.client.as_ref().and_then(|client| {
            self.provider
                .as_ref()
                .map(|provider| client.delete(provider, DATA_FILE))
        });
        match result {
            Some(Ok(())) => {
                self.log(&format!("delete {DATA_FILE} ok"));
                self.list = None;
            }
            Some(Err(code)) => self.log(&format!(
                "delete failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => {}
        }
    }

    fn sync_now(&mut self) {
        if !self.ready() {
            return;
        }
        let result = self.client.as_ref().and_then(|client| {
            self.provider
                .as_ref()
                .map(|provider| client.sync(provider, false))
        });
        match result {
            Some(Ok(())) => self.log("sync pass requested"),
            Some(Err(code)) => self.log(&format!(
                "sync failed: {code} ({})",
                ffi::error_message(code)
            )),
            None => {}
        }
    }

    /// Guard shared by the data operations: logs and reports readiness.
    fn ready(&mut self) -> bool {
        if self.client.is_none() {
            self.log("no client");
            return false;
        }
        if self.provider.is_none() {
            self.log("connect a provider first");
            return false;
        }
        true
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.drain_status();

        egui::TopBottomPanel::top("status_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                ui.label(format!("SDK v{:x}", self.sdk_version));
                ui.separator();
                match &self.status {
                    Some(event) => {
                        let (label, color) = status_display(event.kind);
                        ui.colored_label(color, label);
                        if !event.provider_id.is_empty() {
                            ui.separator();
                            ui.label(&event.provider_id);
                        }
                        if event.pending > 0 {
                            ui.separator();
                            ui.label(format!("queue {}/{}", event.pending, event.total));
                        }
                        if event.error_code != 0 {
                            ui.separator();
                            ui.label(format!("code {}", event.error_code));
                        }
                        if !event.message.is_empty() {
                            ui.separator();
                            ui.label(&event.message);
                        }
                    }
                    None => {
                        ui.colored_label(egui::Color32::GRAY, "no status yet");
                    }
                }
            });
        });

        egui::TopBottomPanel::bottom("log_panel").show(ctx, |ui| {
            ui.add_space(4.0);
            ui.heading("Operation log");
            egui::ScrollArea::vertical()
                .max_height(140.0)
                .show(ui, |ui| {
                    for line in &self.log {
                        ui.monospace(line);
                    }
                });
            ui.add_space(4.0);
        });

        egui::SidePanel::left("provider_panel").show(ctx, |ui| {
            ui.heading("Providers");
            if let Some(error) = &self.init_error {
                ui.colored_label(egui::Color32::RED, format!("client init failed: {error}"));
            }
            let mut clicked: Option<usize> = None;
            for (index, row) in self.providers.iter().enumerate() {
                let label = format!(
                    "{} ({}) [{}]",
                    row.info.display_name,
                    row.info.kind,
                    if row.info.available {
                        "available"
                    } else {
                        "unavailable"
                    }
                );
                let response = ui.add_enabled(
                    row.info.available,
                    egui::SelectableLabel::new(self.selected == Some(index), label),
                );
                let response = if !row.info.label.is_empty() {
                    response.on_hover_text(row.info.label.clone())
                } else {
                    response
                };
                if response.clicked() {
                    clicked = Some(index);
                }
            }
            if let Some(index) = clicked {
                self.selected = Some(index);
                let probe = self.providers.get(index).and_then(|row| {
                    row.probe
                        .as_ref()
                        .map(|p| format!("probe: {} (available={})", p.detail, p.available))
                });
                if let Some(detail) = probe {
                    ui.separator();
                    ui.label(detail);
                }
                self.oauth_url = None;
            }
            if ui.button("Reload registry").clicked() {
                self.reload_providers();
            }
        });

        egui::CentralPanel::default().show(ctx, |ui| {
            ui.columns(2, |columns| {
                // --- connection column ---
                columns[0].heading("Connection");
                columns[0].add_space(4.0);
                let kind = self.selected_kind().unwrap_or_default();
                columns[0].monospace(if kind.is_empty() {
                    "select a provider on the left".to_string()
                } else {
                    kind.clone()
                });
                let is_oauth =
                    matches!(kind.as_str(), "google_drive" | "onedrive" | "huawei_drive");
                if kind == "webdav" || is_oauth {
                    if kind == "webdav" {
                        columns[0].label("Endpoint (WebDAV URL)");
                        columns[0].text_edit_singleline(&mut self.endpoint);
                        columns[0].label("Username");
                        columns[0].text_edit_singleline(&mut self.username);
                        columns[0].label("Password (app password)");
                        columns[0]
                            .add(egui::TextEdit::singleline(&mut self.password).password(true));
                    } else {
                        columns[0].label(
                            "OAuth 2.0 PKCE — vendor credentials live in the core's OAuth config",
                        );
                        if columns[0].button("1. Start OAuth").clicked() {
                            self.oauth_start();
                        }
                        if let Some(url) = &self.oauth_url {
                            columns[0].monospace(url);
                        }
                        columns[0].label("2. Paste the redirect URL");
                        columns[0].text_edit_singleline(&mut self.redirect_url);
                        if columns[0].button("3. Complete OAuth").clicked() {
                            self.oauth_complete();
                        }
                    }
                }
                columns[0].add_space(8.0);
                columns[0].horizontal(|ui| {
                    if ui
                        .add_enabled(!kind.is_empty(), egui::Button::new("Connect"))
                        .clicked()
                    {
                        self.connect_selected();
                    }
                    if ui
                        .add_enabled(self.provider.is_some(), egui::Button::new("Disconnect"))
                        .clicked()
                    {
                        self.disconnect_current();
                    }
                    if ui
                        .add_enabled(self.provider.is_some(), egui::Button::new("Sync now"))
                        .clicked()
                    {
                        self.sync_now();
                    }
                });

                // --- data column ---
                columns[1].heading(format!("Data — {DATA_FILE}"));
                columns[1].add_space(4.0);
                columns[1].horizontal(|ui| {
                    let connected = self.provider.is_some();
                    if ui
                        .add_enabled(connected, egui::Button::new("Load"))
                        .clicked()
                    {
                        self.load_data();
                    }
                    if ui
                        .add_enabled(connected, egui::Button::new("Save"))
                        .clicked()
                    {
                        self.save_data();
                    }
                    if ui
                        .add_enabled(connected, egui::Button::new("List"))
                        .clicked()
                    {
                        self.list_data();
                    }
                    if ui
                        .add_enabled(connected, egui::Button::new("Delete"))
                        .clicked()
                    {
                        self.delete_data();
                    }
                });
                columns[1].add_space(4.0);
                egui::ScrollArea::vertical().show(&mut columns[1], |ui| {
                    ui.add(
                        egui::TextEdit::multiline(&mut self.editor)
                            .desired_width(f32::INFINITY)
                            .desired_rows(16)
                            .code_editor(),
                    );
                });
                if let Some(list) = &self.list {
                    columns[1].separator();
                    columns[1].label(format!("remote entries ({}):", list.total));
                    for uri in list.uris.iter().take(20) {
                        columns[1].monospace(uri);
                    }
                }
            });
        });

        ctx.request_repaint_after(std::time::Duration::from_millis(250));
    }
}

impl Drop for App {
    fn drop(&mut self) {
        if let Some(mut client) = self.client.take() {
            let _ = client.status_unsubscribe();
            if let Some(provider) = self.provider.take() {
                Client::provider_free(provider);
            }
        }
        self.status_bridge = None;
    }
}

fn status_display(kind: i32) -> (&'static str, egui::Color32) {
    match kind {
        STATUS_IDLE => ("idle", egui::Color32::LIGHT_GREEN),
        STATUS_SYNCING => ("syncing", egui::Color32::LIGHT_BLUE),
        STATUS_PROGRESS => ("progress", egui::Color32::LIGHT_BLUE),
        STATUS_ERROR => ("error", egui::Color32::RED),
        STATUS_AUTH_REQUIRED => ("auth required", egui::Color32::YELLOW),
        _ => ("unknown", egui::Color32::GRAY),
    }
}

fn non_empty(value: &str) -> Option<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// The single synced payload lives in `data/` next to the executable, with a
/// current-directory fallback for sandboxes where the exe path is read-only.
fn resolve_data_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let dir = parent.join("data");
            if std::fs::create_dir_all(&dir).is_ok() {
                return dir;
            }
        }
    }
    let dir = std::path::PathBuf::from("data");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

fn wall_clock() -> String {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let secs = now.as_secs() % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}
