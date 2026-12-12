//! Embedded sync-server controls. The same desktop app can host the server and
//! still use the purchase page against the same local inventory database.

use super::*;
use jainam_inventory::sync_discovery::{
    DEFAULT_DISCOVERY_PORT, bind_discovery, serve_discovery_socket,
};
use jainam_inventory::sync_server::{ServerConfig, SyncServer, serve_shared};
use serde::{Deserialize, Serialize};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

const SERVER_SETTINGS_FILE: &str = "sync-server-settings.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ServerSettings {
    bind_ip: String,
    http_port: String,
    discovery_port: String,
    server_name: String,
    state_path: String,
    inventory_path: String,
}

impl ServerSettings {
    fn defaults(database_path: &Path) -> Self {
        let state = database_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("sync-server-state.sqlite3");
        Self {
            bind_ip: "0.0.0.0".into(),
            http_port: "8787".into(),
            discovery_port: DEFAULT_DISCOVERY_PORT.to_string(),
            server_name: "Jainam Book House".into(),
            state_path: state.display().to_string(),
            inventory_path: database_path.display().to_string(),
        }
    }

    fn load(path: &Path, database_path: &Path) -> (Self, Option<String>) {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Self>(&text) {
                Ok(settings) => {
                    let defaults = Self::defaults(database_path);
                    // Old settings may lack a field; keep valid saved values and
                    // fill only empty paths.
                    let mut settings = settings;
                    if settings.state_path.trim().is_empty() {
                        settings.state_path.clone_from(&defaults.state_path);
                    }
                    if settings.inventory_path.trim().is_empty() {
                        settings.inventory_path.clone_from(&defaults.inventory_path);
                    }
                    (settings, None)
                }
                Err(error) => (
                    Self::defaults(database_path),
                    Some(format!("Server settings could not be read: {error}")),
                ),
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                (Self::defaults(database_path), None)
            }
            Err(error) => (
                Self::defaults(database_path),
                Some(format!("Server settings could not be read: {error}")),
            ),
        }
    }

    fn save(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("Could not create {}: {error}", parent.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|error| error.to_string())?;
        std::fs::write(path, text)
            .map_err(|error| format!("Could not save {}: {error}", path.display()))
    }
}

struct RunningServer {
    core: Arc<Mutex<SyncServer>>,
    stop: Arc<AtomicBool>,
    http_thread: Option<JoinHandle<()>>,
    discovery_thread: Option<JoinHandle<()>>,
    http_url: String,
    discovery_port: u16,
}

pub(super) struct ServerPanelState {
    bind_ip: Entity<TextInput>,
    http_port: Entity<TextInput>,
    discovery_port: Entity<TextInput>,
    server_name: Entity<TextInput>,
    state_path: Entity<TextInput>,
    inventory_path: Entity<TextInput>,
    user_login: Entity<TextInput>,
    user_display: Entity<TextInput>,
    user_pin: Entity<TextInput>,
    settings_path: PathBuf,
    running: Option<RunningServer>,
    users: i64,
    sequence: i64,
    status: String,
    status_kind: StatusKind,
    error: Option<String>,
    start_focus: FocusHandle,
    stop_focus: FocusHandle,
    add_user_focus: FocusHandle,
    revoke_user_focus: FocusHandle,
    refresh_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl ServerPanelState {
    pub(super) fn new(cx: &mut Context<PurchaseEntryView>, database_path: &Path) -> Self {
        let settings_path = database_path
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join(SERVER_SETTINGS_FILE);
        let (settings, load_error) = ServerSettings::load(&settings_path, database_path);
        let bind_ip = text_input(cx, "0.0.0.0 or 127.0.0.1");
        set_text(&bind_ip, settings.bind_ip, cx);
        let http_port = text_input(cx, "8787");
        set_text(&http_port, settings.http_port, cx);
        let discovery_port = text_input(cx, "8788");
        set_text(&discovery_port, settings.discovery_port, cx);
        let server_name = text_input(cx, "Server name");
        set_text(&server_name, settings.server_name, cx);
        let state_path = text_input(cx, "Server state database");
        set_text(&state_path, settings.state_path, cx);
        let inventory_path = text_input(cx, "Server inventory database");
        set_text(&inventory_path, settings.inventory_path, cx);
        let user_login = text_input(cx, "Login name");
        let user_display = text_input(cx, "Display name (optional)");
        let user_pin = text_input(cx, "PIN (6-12 digits, never stored)");
        Self {
            bind_ip,
            http_port,
            discovery_port,
            server_name,
            state_path,
            inventory_path,
            user_login,
            user_display,
            user_pin,
            settings_path,
            running: None,
            users: 0,
            sequence: 0,
            status: "Server stopped. Set the bind address and ports, then Start server. The server and this app can use the same inventory database.".into(),
            status_kind: StatusKind::Info,
            error: load_error,
            start_focus: focus_handle(cx),
            stop_focus: focus_handle(cx),
            add_user_focus: focus_handle(cx),
            revoke_user_focus: focus_handle(cx),
            refresh_focus: focus_handle(cx),
            close_focus: focus_handle(cx),
        }
    }

    pub(super) fn focus_initial(&self, window: &mut Window, cx: &App) {
        window.focus(&self.bind_ip.read(cx).handle());
    }

    /// Focus the bind-IP field, used when the shell's Server row opens the
    /// page and the operator's next action is editing the address.
    pub(super) fn focus_bind_ip(&self, window: &mut Window, cx: &App) {
        window.focus(&self.bind_ip.read(cx).handle());
    }

    pub(super) fn is_running(&self) -> bool {
        self.running.is_some()
    }

    fn settings(&self, cx: &App) -> ServerSettings {
        ServerSettings {
            bind_ip: self.bind_ip.read(cx).content().to_string(),
            http_port: self.http_port.read(cx).content().to_string(),
            discovery_port: self.discovery_port.read(cx).content().to_string(),
            server_name: self.server_name.read(cx).content().to_string(),
            state_path: self.state_path.read(cx).content().to_string(),
            inventory_path: self.inventory_path.read(cx).content().to_string(),
        }
    }

    fn refresh_counts(&mut self) {
        if let Some(running) = &self.running {
            if let Ok(core) = running.core.lock() {
                self.users = core.user_count().unwrap_or(self.users);
                self.sequence = core.server_seq().unwrap_or(self.sequence);
            }
        }
    }
}

fn server_field(label_text: &'static str, input: Entity<TextInput>) -> Div {
    div()
        .flex()
        .flex_col()
        .gap_1()
        .child(
            div()
                .text_size(px(10.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme::ink_soft())
                .child(label_text),
        )
        .child(input)
}

fn primary_lan_ip() -> Option<std::net::IpAddr> {
    let socket = std::net::UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    socket.connect(("8.8.8.8", 80)).ok()?;
    socket.local_addr().ok().map(|address| address.ip())
}

fn server_status_color(kind: StatusKind) -> Rgba {
    match kind {
        StatusKind::Info => theme::accent(),
        StatusKind::Warning => theme::warning(),
        StatusKind::Error => theme::danger(),
    }
}

impl PurchaseEntryView {
    pub(super) fn render_server_panel(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        if self.nav_page != NavPage::Server {
            return None;
        }
        let running = self.server_panel.is_running();
        let mut panel = div()
            .id("server-panel")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .gap_2()
            .px_4()
            .py_2()
            .bg(theme::panel_alt())
            .overflow_y_scroll();
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child("Sync server · this device"),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(if running {
                                    theme::accent()
                                } else {
                                    theme::ink_muted()
                                })
                                .child(if running {
                                    format!(
                                        "running · {} users · seq {}",
                                        self.server_panel.users, self.server_panel.sequence
                                    )
                                } else {
                                    "stopped".to_string()
                                }),
                        ),
                )
                .child(self.view_button(
                    "Close server",
                    Some("Esc"),
                    self.server_panel.close_focus.clone(),
                    ButtonAction::ServerClose,
                    ButtonStyle::Secondary,
                    cx,
                )),
        );
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .items_end()
                .gap_2()
                .child(server_field("Bind IP", self.server_panel.bind_ip.clone()).w(px(150.)))
                .child(server_field("HTTP port", self.server_panel.http_port.clone()).w(px(92.)))
                .child(
                    server_field("Discovery port", self.server_panel.discovery_port.clone())
                        .w(px(112.)),
                )
                .child(
                    server_field("Server name", self.server_panel.server_name.clone()).w(px(220.)),
                )
                .child(self.view_button(
                    if running {
                        "Stop server"
                    } else {
                        "Start server"
                    },
                    Some(if running {
                        "Keeps local data"
                    } else {
                        "Uses these paths"
                    }),
                    if running {
                        self.server_panel.stop_focus.clone()
                    } else {
                        self.server_panel.start_focus.clone()
                    },
                    if running {
                        ButtonAction::ServerStop
                    } else {
                        ButtonAction::ServerStart
                    },
                    if running {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Primary
                    },
                    cx,
                )),
        );
        panel = panel.child(
            div()
                .flex()
                .gap_2()
                .items_end()
                .child(server_field("State DB path", self.server_panel.state_path.clone()).flex_1())
                .child(
                    server_field(
                        "Inventory DB path",
                        self.server_panel.inventory_path.clone(),
                    )
                    .flex_1(),
                ),
        );
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(theme::ink_muted())
                        .child("The server inventory defaults to this app's local database. Running the server also lets this page create and edit purchases."),
                )
                .children(self.server_panel.error.clone().map(|error| {
                    div()
                        .text_size(px(10.))
                        .text_color(theme::warning())
                        .child(error)
                })),
        );
        panel = panel.child(
            div()
                .flex()
                .flex_wrap()
                .items_end()
                .gap_2()
                .pt_1()
                .border_t_1()
                .border_color(theme::border())
                .child(server_field("New user", self.server_panel.user_login.clone()).w(px(150.)))
                .child(server_field("Display", self.server_panel.user_display.clone()).w(px(180.)))
                .child(server_field("PIN", self.server_panel.user_pin.clone()).w(px(170.)))
                .child(self.view_button(
                    "Add user",
                    Some("Running server"),
                    self.server_panel.add_user_focus.clone(),
                    ButtonAction::ServerAddUser,
                    if running {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    "Revoke user",
                    Some("By login"),
                    self.server_panel.revoke_user_focus.clone(),
                    ButtonAction::ServerRevokeUser,
                    if running {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    "Refresh",
                    None,
                    self.server_panel.refresh_focus.clone(),
                    ButtonAction::ServerRefresh,
                    if running {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                )),
        );
        panel = panel.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_size(px(10.5))
                        .text_color(server_status_color(self.server_panel.status_kind))
                        .child(self.server_panel.status.clone()),
                )
                .child(
                    div()
                        .text_size(px(9.5))
                        .text_color(theme::ink_muted())
                        .child("LAN HTTP only; terminate TLS externally. PINs are hashed; user PINs are not stored in this form."),
                ),
        );
        if let Some(running) = &self.server_panel.running {
            panel = panel.child(
                div()
                    .text_size(px(9.5))
                    .text_color(theme::ink_muted())
                    .child(format!(
                        "Listening at {} · discovery port {}",
                        running.http_url, running.discovery_port
                    )),
            );
        }
        Some(panel)
    }

    pub(super) fn toggle_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page == NavPage::Server {
            self.close_server(window, cx);
            return;
        }
        self.nav_page = NavPage::Server;
        window.focus(&self.server_panel.bind_ip.read(cx).handle());
        cx.notify();
    }

    pub(super) fn close_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page != NavPage::Server {
            return;
        }
        self.nav_page = NavPage::Purchases;
        self.status = if self.server_panel.is_running() {
            "Closed the server panel. The server is still running in the background; use Server to manage or stop it.".into()
        } else {
            "Closed the server panel. The server is stopped; local data was not changed.".into()
        };
        self.status_kind = StatusKind::Info;
        window.focus(&self.line_form.barcode.read(cx).handle());
        cx.notify();
    }

    pub(super) fn start_server(&mut self, cx: &mut Context<Self>) {
        if self.server_panel.is_running() {
            return;
        }
        let settings = self.server_panel.settings(cx);
        let http_port = match settings.http_port.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.set_server_error("HTTP port must be 1-65535.".into(), cx);
                return;
            }
        };
        let discovery_port = match settings.discovery_port.trim().parse::<u16>() {
            Ok(port) if port > 0 => port,
            _ => {
                self.set_server_error("Discovery port must be 1-65535.".into(), cx);
                return;
            }
        };
        if settings.bind_ip.trim().is_empty()
            || settings.state_path.trim().is_empty()
            || settings.inventory_path.trim().is_empty()
        {
            self.set_server_error("Bind IP and both database paths are required.".into(), cx);
            return;
        }
        let mut config = ServerConfig::new(
            PathBuf::from(settings.state_path.trim()),
            PathBuf::from(settings.inventory_path.trim()),
        );
        config.bind = format!("{}:{http_port}", settings.bind_ip.trim());
        let server = match SyncServer::open(&config) {
            Ok(server) => Arc::new(Mutex::new(server)),
            Err(error) => {
                self.set_server_error(format!("Server database could not be opened: {error}"), cx);
                return;
            }
        };
        let listener = match TcpListener::bind(&config.bind) {
            Ok(listener) => listener,
            Err(error) => {
                self.set_server_error(format!("Could not bind {}: {error}", config.bind), cx);
                return;
            }
        };
        let (discovery_socket, discovery_error) =
            match bind_discovery(settings.bind_ip.trim(), discovery_port) {
                Ok(socket) => (Some(socket), None),
                Err(error) => (
                    None,
                    Some(format!(
                        "HTTP server started, but discovery is unavailable: {error}"
                    )),
                ),
            };
        let stop = Arc::new(AtomicBool::new(false));
        let http_stop = Arc::clone(&stop);
        let http_server = Arc::clone(&server);
        let http_thread = std::thread::spawn(move || {
            if let Err(error) = serve_shared(listener, http_server, http_stop) {
                eprintln!("embedded sync server stopped: {error}");
            }
        });
        let name = if settings.server_name.trim().is_empty() {
            "Jainam Book House".to_string()
        } else {
            settings.server_name.trim().to_string()
        };
        let discovery_thread = discovery_socket.map(|socket| {
            let discovery_stop = Arc::clone(&stop);
            std::thread::spawn(move || {
                if let Err(error) = serve_discovery_socket(socket, &name, http_port, discovery_stop)
                {
                    eprintln!("sync discovery stopped: {error}");
                }
            })
        });
        let local_host = if settings.bind_ip.trim() == "0.0.0.0" {
            "127.0.0.1"
        } else {
            settings.bind_ip.trim()
        };
        let http_url = format!("http://{local_host}:{http_port}");
        let saved = settings.save(&self.server_panel.settings_path);
        let lan_note = if settings.bind_ip.trim() == "0.0.0.0" {
            match primary_lan_ip() {
                Some(ip) => format!(" LAN clients can use http://{ip}:{http_port}."),
                None => " Use Find server on a client, or enter this machine's LAN IP manually."
                    .to_string(),
            }
        } else {
            String::new()
        };
        let users = server
            .lock()
            .map(|core| core.user_count().unwrap_or(0))
            .unwrap_or(0);
        let sequence = server
            .lock()
            .map(|core| core.server_seq().unwrap_or(0))
            .unwrap_or(0);
        self.server_panel.running = Some(RunningServer {
            core: server,
            stop,
            http_thread: Some(http_thread),
            discovery_thread,
            http_url: http_url.clone(),
            discovery_port,
        });
        self.server_panel.users = users;
        self.server_panel.sequence = sequence;
        self.server_panel.status = format!(
            "Server running. Local URL {http_url}. Discovery port {discovery_port}.{lan_note} Another counter can use Find server or enter the LAN address manually."
        );
        self.server_panel.status_kind = StatusKind::Info;
        self.server_panel.error = saved
            .err()
            .map(|error| format!("Settings were not saved: {error}"))
            .or(discovery_error);
        // Make this host's client point at its own server; the user still signs in.
        self.sync_panel.set_server_url(http_url, cx);
        self.status = self.server_panel.status.clone();
        self.status_kind = StatusKind::Info;
        cx.notify();
    }

    pub(super) fn stop_server(&mut self, cx: &mut Context<Self>) {
        let Some(mut running) = self.server_panel.running.take() else {
            return;
        };
        running.stop.store(true, Ordering::SeqCst);
        if let Some(thread) = running.http_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = running.discovery_thread.take() {
            let _ = thread.join();
        }
        self.server_panel.status =
            "Server stopped. Remote counters can no longer sync; local data is unchanged.".into();
        self.server_panel.status_kind = StatusKind::Info;
        self.status = self.server_panel.status.clone();
        cx.notify();
    }

    pub(super) fn add_server_user(&mut self, cx: &mut Context<Self>) {
        let Some(running) = &self.server_panel.running else {
            self.set_server_error("Start the server before adding a user.".into(), cx);
            return;
        };
        let login = self
            .server_panel
            .user_login
            .read(cx)
            .content()
            .trim()
            .to_string();
        let display = self
            .server_panel
            .user_display
            .read(cx)
            .content()
            .trim()
            .to_string();
        let pin = self
            .server_panel
            .user_pin
            .read(cx)
            .content()
            .trim()
            .to_string();
        if login.is_empty() || pin.is_empty() {
            self.set_server_error("Login and PIN are required to add a user.".into(), cx);
            return;
        }
        let result = running
            .core
            .lock()
            .map_err(|_| "server core lock failed".to_string())
            .and_then(|mut core| {
                core.add_user(&login, &display, &pin)
                    .map(|_| ())
                    .map_err(|error| error.to_string())
            });
        match result {
            Ok(()) => {
                self.server_panel
                    .user_pin
                    .update(cx, |input, cx| input.clear(cx));
                self.server_panel.refresh_counts();
                self.server_panel.status = format!(
                    "Added server user {login}. The PIN is hashed; it was not stored in the app or logs."
                );
                self.server_panel.status_kind = StatusKind::Info;
                self.server_panel.error = None;
                self.status = self.server_panel.status.clone();
            }
            Err(error) => self.set_server_error(format!("User was not added: {error}"), cx),
        }
        cx.notify();
    }

    pub(super) fn revoke_server_user(&mut self, cx: &mut Context<Self>) {
        let Some(running) = &self.server_panel.running else {
            self.set_server_error("Start the server before revoking a user.".into(), cx);
            return;
        };
        let login = self
            .server_panel
            .user_login
            .read(cx)
            .content()
            .trim()
            .to_string();
        if login.is_empty() {
            self.set_server_error("Enter the login name to revoke.".into(), cx);
            return;
        }
        let result = running
            .core
            .lock()
            .map_err(|_| "server core lock failed".to_string())
            .and_then(|mut core| core.revoke_user(&login).map_err(|error| error.to_string()));
        match result {
            Ok(()) => {
                self.server_panel.refresh_counts();
                self.server_panel.status = format!(
                    "Revoked user {login} and its active tokens. Local data on clients is not deleted."
                );
                self.server_panel.status_kind = StatusKind::Warning;
                self.server_panel.error = None;
                self.status = self.server_panel.status.clone();
            }
            Err(error) => self.set_server_error(format!("User was not revoked: {error}"), cx),
        }
        cx.notify();
    }

    pub(super) fn refresh_server(&mut self, cx: &mut Context<Self>) {
        if self.server_panel.running.is_none() {
            return;
        }
        self.server_panel.refresh_counts();
        self.server_panel.status = format!(
            "Server running. {} user(s); operation sequence {}.",
            self.server_panel.users, self.server_panel.sequence
        );
        self.server_panel.status_kind = StatusKind::Info;
        self.status = self.server_panel.status.clone();
        cx.notify();
    }

    fn set_server_error(&mut self, message: String, cx: &mut Context<Self>) {
        self.server_panel.status = message.clone();
        self.server_panel.status_kind = StatusKind::Error;
        self.server_panel.error = Some(message.clone());
        self.status = message;
        self.status_kind = StatusKind::Error;
        cx.notify();
    }
}
