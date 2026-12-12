//! Master/slave sync and login page.
//!
//! The page edits only device-local connection settings. The PIN lives in the
//! in-memory text field for one request and is never written to `sync_state`,
//! the raw draft snapshot, or a log. Login and sync run on GPUI's background
//! executor; only the small, local status/cache reads happen on the UI thread.
//! No remote change silently replaces the open bill.

use super::*;
use jainam_inventory::storage::{LocalStore, StorageError, SyncConflictRecord};
use jainam_inventory::sync_client::{self, SyncError, SyncOutcome};
use jainam_inventory::sync_discovery::{DEFAULT_DISCOVERY_PORT, discover_servers};

const SYNC_SERVER_KEY: &str = "sync_server";
const SYNC_LOGIN_KEY: &str = "sync_login";
const SYNC_DEVICE_NAME_KEY: &str = "sync_device_name";
const SYNC_TOKEN_KEY: &str = "sync_token";
const SYNC_TOKEN_EXPIRY_KEY: &str = "sync_token_expires_at_ms";
const SYNC_CONFLICT_DISPLAY_LIMIT: usize = 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncSession {
    SignedOut,
    SignedIn,
    Expired,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncCachedState {
    session: SyncSession,
    pending: usize,
    conflicts: usize,
}

impl Default for SyncCachedState {
    fn default() -> Self {
        Self {
            session: SyncSession::SignedOut,
            pending: 0,
            conflicts: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncJob {
    Login,
    Sync,
}

impl SyncJob {
    fn label(self) -> &'static str {
        match self {
            Self::Login => "Signing in",
            Self::Sync => "Syncing",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncFieldPrefill {
    server: String,
    login: String,
    device: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SyncFieldValues {
    server: String,
    login: String,
    device: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SyncValidation {
    ServerRequired,
    LoginRequired,
    PinRequired,
}

impl SyncValidation {
    fn message(self) -> &'static str {
        match self {
            Self::ServerRequired => {
                "Enter the sync server URL, for example http://192.168.1.10:8787."
            }
            Self::LoginRequired => "Enter the sync user ID.",
            Self::PinRequired => "Enter the PIN for sign-in.",
        }
    }
}

pub(super) struct SyncPanelState {
    server: Entity<TextInput>,
    login: Entity<TextInput>,
    pin: Entity<TextInput>,
    device: Entity<TextInput>,
    cached: SyncCachedState,
    conflicts: Vec<SyncConflictRecord>,
    status: String,
    status_kind: StatusKind,
    discovering: bool,
    busy: Option<SyncJob>,
    pending_fields: Option<SyncFieldValues>,
    state_error: Option<String>,
    login_focus: FocusHandle,
    now_focus: FocusHandle,
    signout_focus: FocusHandle,
    retry_focus: FocusHandle,
    discover_focus: FocusHandle,
    close_focus: FocusHandle,
}

impl SyncPanelState {
    pub(super) fn new(
        cx: &mut Context<PurchaseEntryView>,
        store: Option<&LocalStore>,
        fallback_device: &str,
    ) -> Self {
        let mut read_error = None;
        let saved_server = read_sync_text(store, SYNC_SERVER_KEY, &mut read_error);
        let saved_login = read_sync_text(store, SYNC_LOGIN_KEY, &mut read_error);
        let saved_device = read_sync_text(store, SYNC_DEVICE_NAME_KEY, &mut read_error);
        let prefill = prefill_sync_fields(saved_server, saved_login, saved_device, fallback_device);

        let server = text_input(cx, "http://192.168.1.10:8787");
        set_text(&server, prefill.server, cx);
        let login = text_input(cx, "User ID");
        set_text(&login, prefill.login, cx);
        // Starts blank always: a stored PIN must never be loaded or displayed.
        let pin = text_input(cx, "PIN (never stored)");
        let device = text_input(cx, "Device name");
        set_text(&device, prefill.device, cx);

        let mut panel = Self {
            server,
            login,
            pin,
            device,
            cached: SyncCachedState::default(),
            conflicts: Vec::new(),
            status: String::new(),
            status_kind: StatusKind::Info,
            discovering: false,
            busy: None,
            pending_fields: None,
            state_error: read_error,
            login_focus: focus_handle(cx),
            now_focus: focus_handle(cx),
            signout_focus: focus_handle(cx),
            retry_focus: focus_handle(cx),
            discover_focus: focus_handle(cx),
            close_focus: focus_handle(cx),
        };
        if let Err(error) = panel.refresh(store) {
            panel.state_error = Some(format!("Could not read cached sync state: {error}"));
        }
        panel.status = initial_sync_status(&panel.cached, store.is_some());
        panel.status_kind = initial_sync_status_kind(&panel.cached, store.is_some());
        panel
    }

    fn refresh(&mut self, store: Option<&LocalStore>) -> Result<(), StorageError> {
        let Some(store) = store else {
            self.cached = SyncCachedState::default();
            self.conflicts.clear();
            self.state_error =
                Some("Local inventory database unavailable; sync state cannot be read.".into());
            return Ok(());
        };
        let token = store.sync_state_get(SYNC_TOKEN_KEY)?;
        let expiry = store.sync_state_get(SYNC_TOKEN_EXPIRY_KEY)?;
        let pending = store.pending_sync_operations(200)?.len();
        let conflicts = store.sync_conflicts()?;
        self.cached = SyncCachedState {
            session: token_session(token.as_deref(), expiry.as_deref(), sync_client::now_ms()),
            pending,
            conflicts: conflicts.len(),
        };
        self.conflicts = conflicts;
        self.state_error = None;
        Ok(())
    }

    fn apply_outcome(&mut self, outcome: &SyncOutcome) {
        self.cached.pending = outcome.pending;
        self.cached.conflicts = outcome.conflicts.len();
        self.conflicts = outcome.conflicts.clone();
    }

    fn nav_subtitle(&self, device_short: &str) -> String {
        sync_nav_subtitle(device_short, &self.cached)
    }

    pub(super) fn set_server_url(
        &self,
        text: impl Into<SharedString>,
        cx: &mut Context<PurchaseEntryView>,
    ) {
        set_text(&self.server, text, cx);
    }

    pub(super) fn focus_initial(&self, window: &mut Window, cx: &App) {
        if self.server.read(cx).content().trim().is_empty() {
            window.focus(&self.server.read(cx).handle());
        } else {
            window.focus(&self.login.read(cx).handle());
        }
    }

    /// Focus the server URL field, used when the shell's Sync row opens the
    /// page and the operator's next action is editing the address.
    pub(super) fn focus_server(&self, window: &mut Window, cx: &App) {
        window.focus(&self.server.read(cx).handle());
    }

    fn is_busy(&self) -> bool {
        self.busy.is_some()
    }

    fn is_working(&self) -> bool {
        self.busy.is_some() || self.discovering
    }
}

impl PurchaseEntryView {
    /// Concise, real navigation subtitle. This is a cached-state read only; it
    /// never performs a network request or opens another database connection.
    pub(super) fn sync_nav_subtitle(&self) -> String {
        self.sync_panel
            .nav_subtitle(&self.device_id.to_string()[..8])
    }

    pub(super) fn render_sync_panel(&self, cx: &mut Context<Self>) -> Option<gpui::Stateful<Div>> {
        if self.nav_page != NavPage::Sync {
            return None;
        }

        let has_store = self.local_store.is_some();
        let busy = self.sync_panel.is_working();
        let interactive = has_store && !busy;
        let conflict_count = self.sync_panel.conflicts.len();
        let status_color = sync_status_color(self.sync_panel.status_kind);
        let state_error = self.sync_panel.state_error.clone();
        let status = self.sync_panel.status.clone();

        let mut panel = div()
            .id("sync-panel")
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
                                .child("Sync with server"),
                        )
                        .child(
                            div()
                                .text_size(px(10.))
                                .text_color(theme::ink_muted())
                                .child(format!(
                                    "Device {} · {}",
                                    &self.device_id.to_string()[..8],
                                    if has_store {
                                        "local database ready"
                                    } else {
                                        "local database unavailable"
                                    }
                                )),
                        )
                        .children(busy.then(|| {
                            div()
                                .text_size(px(10.))
                                .text_color(theme::accent())
                                .child(format!(
                                    "{}…",
                                    self.sync_panel
                                        .busy
                                        .map(SyncJob::label)
                                        .unwrap_or("Working")
                                ))
                        })),
                )
                .child(self.view_button(
                    "Close sync",
                    Some("Esc"),
                    self.sync_panel.close_focus.clone(),
                    ButtonAction::SyncClose,
                    ButtonStyle::Secondary,
                    cx,
                )),
        );

        panel = panel.child(
            div()
                .flex()
                .items_end()
                .gap_3()
                .child(
                    sync_field("Server URL", self.sync_panel.server.clone())
                        .flex_1()
                        .min_w(px(240.)),
                )
                .child(sync_field("User ID", self.sync_panel.login.clone()).w(px(150.)))
                .child(sync_field("PIN · never stored", self.sync_panel.pin.clone()).w(px(170.)))
                .child(sync_field("Device name", self.sync_panel.device.clone()).w(px(200.))),
        );

        panel = panel.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(self.view_button(
                    "Sign in",
                    Some("PIN not saved"),
                    self.sync_panel.login_focus.clone(),
                    ButtonAction::SyncLogin,
                    if interactive {
                        ButtonStyle::Primary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    "Sync now",
                    Some("Cached token or PIN"),
                    self.sync_panel.now_focus.clone(),
                    ButtonAction::SyncNow,
                    if interactive {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    "Sign out",
                    Some("Keeps local data"),
                    self.sync_panel.signout_focus.clone(),
                    ButtonAction::SyncSignOut,
                    if interactive {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    if self.sync_panel.discovering {
                        "Finding server…"
                    } else {
                        "Find server"
                    },
                    Some("LAN discovery"),
                    self.sync_panel.discover_focus.clone(),
                    ButtonAction::SyncDiscover,
                    if interactive && !self.sync_panel.discovering {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .child(self.view_button(
                    format!("Retry conflicts ({conflict_count})"),
                    Some("Pulled only"),
                    self.sync_panel.retry_focus.clone(),
                    ButtonAction::SyncRetryConflicts,
                    if interactive && conflict_count > 0 {
                        ButtonStyle::Secondary
                    } else {
                        ButtonStyle::Disabled
                    },
                    cx,
                ))
                .children(busy.then(|| {
                    div()
                        .text_size(px(9.5))
                        .text_color(theme::ink_muted())
                        .child("A background request is running; actions are disabled.")
                })),
        );

        panel = panel.child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(status_color)
                        .child(status),
                )
                .children(state_error.map(|error| {
                    div()
                        .text_size(px(10.))
                        .text_color(theme::warning())
                        .child(error)
                })),
        );

        if !self.sync_panel.conflicts.is_empty() {
            panel = panel.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .pt_1()
                    .border_t_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::warning())
                            .child(format!(
                                "{} conflict(s) need review",
                                self.sync_panel.conflicts.len()
                            )),
                    )
                    .child(
                        div()
                            .text_size(px(9.5))
                            .text_color(theme::ink_muted())
                            .child(format!(
                                "Showing up to {SYNC_CONFLICT_DISPLAY_LIMIT}. Retry applies pulled operations only; push-side conflicts and three-way merges are not attempted."
                            )),
                    )
                    .children(self.sync_panel.conflicts.iter().take(
                        SYNC_CONFLICT_DISPLAY_LIMIT,
                    ).map(|conflict| {
                        let revisions = conflict_revision_label(
                            conflict.current_revision,
                            conflict.current_completed_revision,
                        );
                        div()
                            .flex()
                            .items_start()
                            .gap_2()
                            .child(
                                div()
                                    .w(px(78.))
                                    .text_size(px(9.5))
                                    .text_color(theme::warning())
                                    .child(conflict.kind.clone()),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_0()
                                    .child(
                                        div()
                                            .text_size(px(10.))
                                            .text_color(theme::ink_soft())
                                            .child(conflict.reason.clone()),
                                    )
                                    .children((!revisions.is_empty()).then(|| {
                                        div()
                                            .text_size(px(9.))
                                            .text_color(theme::ink_muted())
                                            .child(revisions)
                                    })),
                            )
                    })),
            );
        }

        Some(panel)
    }

    pub(super) fn toggle_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page == NavPage::Sync {
            self.close_sync(window, cx);
            return;
        }
        // Cached counts/token state can change from CLI or another process.
        let _ = self.refresh_sync_cached();
        self.nav_page = NavPage::Sync;
        cx.notify();
        window.focus(&self.sync_panel.server.read(cx).handle());
    }

    pub(super) fn close_sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.nav_page != NavPage::Sync {
            return;
        }
        self.nav_page = NavPage::Purchases;
        self.status = if self.sync_panel.is_busy() {
            "Closed the sync panel. The background request is still running and will report when it finishes. No bill was replaced.".to_string()
        } else {
            "Closed the sync panel. No connection settings, local bills, or pending operations were changed.".to_string()
        };
        self.status_kind = StatusKind::Info;
        window.focus(&self.line_form.barcode.read(cx).handle());
        cx.notify();
    }

    pub(super) fn discover_sync_server(&mut self, auto: bool, cx: &mut Context<Self>) {
        if self.sync_panel.is_working() {
            return;
        }
        self.sync_panel.discovering = true;
        // Auto-discovery does not yank the user onto the Sync page; the result
        // is reported in the status line and the nav/sidebar subtitle instead.
        self.set_sync_status(
            if auto {
                "Searching the local network for a sync server…".to_string()
            } else {
                "Searching the local network again…".to_string()
            },
            StatusKind::Info,
            cx,
        );
        let task = cx.background_spawn(async move {
            discover_servers(
                DEFAULT_DISCOVERY_PORT,
                std::time::Duration::from_millis(1600),
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                this.sync_panel.discovering = false;
                match result {
                    Ok(servers) if !servers.is_empty() => {
                        let first = servers[0].http_url();
                        this.sync_panel.set_server_url(first.clone(), cx);
                        let suffix = if servers.len() == 1 {
                            String::new()
                        } else {
                            format!(
                                " {} servers were found; the first was selected, or enter the intended address.",
                                servers.len()
                            )
                        };
                        this.set_sync_status(
                            format!(
                                "Found sync server {} at {first}.{suffix} Enter the user ID and PIN, then Sign in.",
                                servers[0].name
                            ),
                            StatusKind::Info,
                            cx,
                        );
                    }
                    Ok(_) => {
                        this.set_sync_status(
                            format!(
                                "No sync server answered discovery on port {DEFAULT_DISCOVERY_PORT}. Enter the server IP/port manually, then Sign in."
                            ),
                            StatusKind::Warning,
                            cx,
                        );
                    }
                    Err(error) => {
                        this.set_sync_status(
                            format!(
                                "Server discovery failed: {error}. Enter the server IP/port manually."
                            ),
                            StatusKind::Warning,
                            cx,
                        );
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn sync_login(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_panel.is_busy() {
            return;
        }
        if self.local_store.is_none() {
            self.set_sync_status(
                sync_unavailable_status().to_string(),
                StatusKind::Warning,
                cx,
            );
            return;
        }

        let server = self.sync_panel.server.read(cx).content().to_string();
        let login = self.sync_panel.login.read(cx).content().to_string();
        let pin = self.sync_panel.pin.read(cx).content().to_string();
        if let Err(validation) = validate_sync_login_fields(&server, &login, &pin) {
            self.set_sync_status(validation.message().to_string(), StatusKind::Error, cx);
            return;
        }
        let device = effective_device_name(
            &self.sync_panel.device.read(cx).content(),
            &self.device_display_name,
        );
        let saved_fields = SyncFieldValues {
            server: server.clone(),
            login: login.clone(),
            device: device.clone(),
        };

        let database_path = self.database_path.clone();
        let device_id = self.device_id;
        let pin = pin.trim().to_string();
        self.sync_panel.busy = Some(SyncJob::Login);
        self.sync_panel.pending_fields = Some(saved_fields);
        self.set_sync_status(
            "Signing in… The PIN is sent only for this request and is never stored.".to_string(),
            StatusKind::Info,
            cx,
        );
        let task = cx.background_spawn(async move {
            sync_client::login_database(&database_path, &server, &login, &pin, device_id, &device)
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| this.finish_sync_login(result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_sync_login(
        &mut self,
        result: Result<jainam_inventory::sync_protocol::LoginResponse, SyncError>,
        cx: &mut Context<Self>,
    ) {
        self.sync_panel.busy = None;
        match result {
            Ok(response) => {
                self.sync_panel.pin.update(cx, |input, cx| input.clear(cx));
                let persist_error = self.persist_pending_sync_fields();
                let refresh_error = self.refresh_sync_cached().err();
                let minutes =
                    token_minutes_remaining(response.expires_at_ms, sync_client::now_ms());
                let mut text = format!(
                    "Signed in as {} ({}). Token cached for about {} minute(s); the PIN was not stored. Local bills, drafts, and conflicts were not changed.",
                    response.display_name,
                    response.login_name,
                    minutes.max(1)
                );
                if let Some(error) = persist_error {
                    text.push_str(&format!(
                        " Connection settings could not be saved locally: {error}."
                    ));
                }
                if let Some(error) = refresh_error {
                    text.push_str(&format!(
                        " Cached panel state could not be refreshed: {error}."
                    ));
                }
                self.set_sync_status(text, StatusKind::Info, cx);
                // The connect/sign-in screen has done its job; go to the
                // workspace so the user is never left on a settings page.
                self.nav_page = NavPage::Purchases;
                cx.notify();
            }
            Err(error) => {
                self.sync_panel.pending_fields = None;
                let (text, kind) = login_failure_status(&error);
                self.set_sync_status(text, kind, cx);
            }
        }
    }

    pub(super) fn sync_now(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_panel.is_busy() {
            return;
        }
        if self.local_store.is_none() {
            self.set_sync_status(
                sync_unavailable_status().to_string(),
                StatusKind::Warning,
                cx,
            );
            return;
        }

        let server = self.sync_panel.server.read(cx).content().to_string();
        let login = self.sync_panel.login.read(cx).content().to_string();
        if let Err(validation) = validate_sync_request_fields(&server, &login) {
            self.set_sync_status(validation.message().to_string(), StatusKind::Error, cx);
            return;
        }
        let pin_raw = self.sync_panel.pin.read(cx).content().to_string();
        let pin = (!pin_raw.trim().is_empty()).then(|| pin_raw.trim().to_string());
        let device = effective_device_name(
            &self.sync_panel.device.read(cx).content(),
            &self.device_display_name,
        );
        let saved_fields = SyncFieldValues {
            server: server.clone(),
            login: login.clone(),
            device: device.clone(),
        };

        let database_path = self.database_path.clone();
        let device_id = self.device_id;
        self.sync_panel.busy = Some(SyncJob::Sync);
        self.sync_panel.pending_fields = Some(saved_fields);
        self.set_sync_status(
            "Syncing… A valid cached token is used without a PIN; otherwise the PIN is used for one sign-in. The open bill is not replaced.".to_string(),
            StatusKind::Info,
            cx,
        );
        let task = cx.background_spawn(async move {
            sync_client::sync_database(
                &database_path,
                &server,
                &login,
                pin.as_deref(),
                device_id,
                &device,
            )
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| this.finish_sync(result, cx))
                .ok();
        })
        .detach();
    }

    fn finish_sync(&mut self, result: Result<SyncOutcome, SyncError>, cx: &mut Context<Self>) {
        self.sync_panel.busy = None;
        match result {
            Ok(outcome) => {
                self.sync_panel.pin.update(cx, |input, cx| input.clear(cx));
                self.sync_panel.apply_outcome(&outcome);
                let persist_error = self.persist_pending_sync_fields();
                let refresh_error = self.refresh_sync_cached().err();
                let (mut text, kind) = sync_completion_status(&outcome);
                if let Some(error) = persist_error {
                    text.push_str(&format!(
                        " Connection settings could not be saved locally: {error}."
                    ));
                }
                if let Some(error) = refresh_error {
                    text.push_str(&format!(
                        " Cached panel state could not be refreshed: {error}."
                    ));
                }
                self.set_sync_status(text, kind, cx);
            }
            Err(error) => {
                let (text, kind) = sync_failure_status(&error);
                self.set_sync_status(text, kind, cx);
            }
        }
    }

    pub(super) fn sync_sign_out(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_panel.is_busy() {
            return;
        }
        if self.local_store.is_none() {
            self.set_sync_status(
                sync_unavailable_status().to_string(),
                StatusKind::Warning,
                cx,
            );
            return;
        }

        let result = match self.local_store.as_mut() {
            Some(store) => store
                .sync_state_set(SYNC_TOKEN_KEY, "")
                .and_then(|()| store.sync_state_set(SYNC_TOKEN_EXPIRY_KEY, "")),
            None => unreachable!("checked above"),
        };
        match result {
            Ok(()) => {
                self.sync_panel.pin.update(cx, |input, cx| input.clear(cx));
                let refresh_error = self.refresh_sync_cached().err();
                let mut text = "Signed out. The cached token and expiry were cleared in sync_state. Local bills, drafts, pending operations, and conflicts were not deleted; the PIN field was cleared.".to_string();
                if let Some(error) = refresh_error {
                    text.push_str(&format!(
                        " Cached panel state could not be refreshed: {error}."
                    ));
                }
                self.set_sync_status(text, StatusKind::Info, cx);
            }
            Err(error) => {
                self.set_sync_status(
                    format!("Could not sign out: {error}. The cached token may still be present; no local data was deleted."),
                    StatusKind::Error,
                    cx,
                );
            }
        }
    }

    pub(super) fn sync_retry_conflicts(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.sync_panel.is_busy() {
            return;
        }
        let result = match self.local_store.as_mut() {
            Some(store) => sync_client::retry_conflicts(store),
            None => {
                self.set_sync_status(
                    sync_unavailable_status().to_string(),
                    StatusKind::Warning,
                    cx,
                );
                return;
            }
        };
        match result {
            Ok((applied, skipped)) => {
                let refresh_error = self.refresh_sync_cached().err();
                let (mut text, kind) = retry_conflicts_status(applied, skipped);
                if let Some(error) = refresh_error {
                    text.push_str(&format!(
                        " Cached panel state could not be refreshed: {error}."
                    ));
                }
                self.set_sync_status(text, kind, cx);
            }
            Err(error) => {
                self.set_sync_status(
                    format!("Conflict retry failed: {error}. No merge was attempted and no conflict was silently discarded."),
                    StatusKind::Error,
                    cx,
                );
            }
        }
    }

    fn persist_sync_fields(
        &mut self,
        server: &str,
        login: &str,
        device: &str,
    ) -> Result<(), String> {
        let Some(store) = self.local_store.as_mut() else {
            return Err("local inventory database unavailable".into());
        };
        store
            .sync_state_set(SYNC_SERVER_KEY, server.trim())
            .and_then(|()| store.sync_state_set(SYNC_LOGIN_KEY, login.trim()))
            .and_then(|()| store.sync_state_set(SYNC_DEVICE_NAME_KEY, device.trim()))
            .map_err(|error| error.to_string())
    }

    fn persist_pending_sync_fields(&mut self) -> Option<String> {
        let fields = self.sync_panel.pending_fields.take()?;
        self.persist_sync_fields(&fields.server, &fields.login, &fields.device)
            .err()
    }

    pub(super) fn refresh_sync_cached(&mut self) -> Result<(), String> {
        let result = {
            let store = self.local_store.as_ref();
            self.sync_panel.refresh(store)
        };
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let message = error.to_string();
                self.sync_panel.state_error =
                    Some(format!("Could not read cached sync state: {message}"));
                Err(message)
            }
        }
    }

    fn set_sync_status(&mut self, text: String, kind: StatusKind, cx: &mut Context<Self>) {
        self.sync_panel.status = text.clone();
        self.sync_panel.status_kind = kind;
        // Keep the bottom session status honest even if the panel was closed
        // while a background request finished.
        self.status = text;
        self.status_kind = kind;
        cx.notify();
    }
}

fn sync_field(label_text: &'static str, input: Entity<TextInput>) -> Div {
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

fn read_sync_text(
    store: Option<&LocalStore>,
    key: &str,
    error: &mut Option<String>,
) -> Option<String> {
    let store = store?;
    match store.sync_state_get(key) {
        Ok(value) => value,
        Err(err) => {
            if error.is_none() {
                *error = Some(format!("Could not read cached {key}: {err}"));
            }
            None
        }
    }
}

fn prefill_sync_fields(
    server: Option<String>,
    login: Option<String>,
    device: Option<String>,
    fallback_device: &str,
) -> SyncFieldPrefill {
    let device = device
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| effective_device_name("", fallback_device));
    SyncFieldPrefill {
        server: server.unwrap_or_default(),
        login: login.unwrap_or_default(),
        device,
    }
}

fn effective_device_name(raw: &str, fallback: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() {
        trimmed.to_string()
    } else {
        fallback.trim().to_string()
    }
}

fn token_session(token: Option<&str>, expiry_ms: Option<&str>, now_ms: i64) -> SyncSession {
    let Some(token) = token.map(str::trim).filter(|value| !value.is_empty()) else {
        return SyncSession::SignedOut;
    };
    let expiry = expiry_ms.and_then(|value| value.trim().parse::<i64>().ok());
    match expiry {
        Some(expiry) if expiry > now_ms => SyncSession::SignedIn,
        _ => {
            let _ = token;
            SyncSession::Expired
        }
    }
}

fn token_minutes_remaining(expires_at_ms: i64, now_ms: i64) -> i64 {
    let remaining = expires_at_ms.saturating_sub(now_ms);
    if remaining <= 0 {
        0
    } else {
        (remaining + 59_999) / 60_000
    }
}

fn validate_sync_login_fields(server: &str, login: &str, pin: &str) -> Result<(), SyncValidation> {
    validate_sync_request_fields(server, login)?;
    if pin.trim().is_empty() {
        return Err(SyncValidation::PinRequired);
    }
    Ok(())
}

fn validate_sync_request_fields(server: &str, login: &str) -> Result<(), SyncValidation> {
    if server.trim().is_empty() {
        return Err(SyncValidation::ServerRequired);
    }
    if login.trim().is_empty() {
        return Err(SyncValidation::LoginRequired);
    }
    Ok(())
}

fn sync_nav_subtitle(device_short: &str, cached: &SyncCachedState) -> String {
    format!("Device {device_short} · {}", sync_nav_status(cached))
}

fn sync_nav_status(cached: &SyncCachedState) -> String {
    let mut text = match cached.session {
        SyncSession::SignedIn => "Sync: signed in".to_string(),
        SyncSession::Expired => "Sync: token expired".to_string(),
        SyncSession::SignedOut => "Sync: signed out".to_string(),
    };
    if cached.pending > 0 {
        text.push_str(&format!(" · {} pending", cached.pending));
    }
    if cached.conflicts > 0 {
        text.push_str(&format!(
            " · {} conflict{}",
            cached.conflicts,
            if cached.conflicts == 1 { "" } else { "s" }
        ));
    }
    text
}

fn initial_sync_status(cached: &SyncCachedState, has_store: bool) -> String {
    if !has_store {
        return sync_unavailable_status().to_string();
    }
    match cached.session {
        SyncSession::SignedIn => {
            "Signed in with a cached token. Sync now can use it until it expires; enter the PIN to renew or switch accounts.".to_string()
        }
        SyncSession::Expired => {
            "The cached sign-in token has expired. Enter the PIN and Sign in again, or use Sync now with the PIN to renew.".to_string()
        }
        SyncSession::SignedOut => {
            "Not signed in. Enter the server URL, user ID and PIN, then Sign in. The PIN is sent only for sign-in and is never stored.".to_string()
        }
    }
}

fn initial_sync_status_kind(cached: &SyncCachedState, has_store: bool) -> StatusKind {
    if !has_store {
        StatusKind::Warning
    } else if cached.session == SyncSession::Expired {
        StatusKind::Warning
    } else {
        StatusKind::Info
    }
}

fn sync_unavailable_status() -> &'static str {
    "Sync unavailable: the local inventory database could not be opened, so server/login fields cannot be saved and no token can be checked. Actions are disabled; no PIN is stored."
}

fn login_failure_status(error: &SyncError) -> (String, StatusKind) {
    let text = match error {
        SyncError::Io(_) => format!(
            "Sign-in failed (network): {error}. No token was stored; the PIN remains only in this field."
        ),
        SyncError::Url(_) => format!(
            "Sign-in failed (server URL): {error}. No token was stored; the PIN remains only in this field."
        ),
        _ => format!(
            "Sign-in failed: {error}. No token was stored; the PIN remains only in this field."
        ),
    };
    (text, StatusKind::Error)
}

fn sync_failure_status(error: &SyncError) -> (String, StatusKind) {
    let text = match error {
        SyncError::Io(_) => format!(
            "Sync failed (network): {error}. The run was not confirmed complete; review pending and conflicts before retrying. The open bill was not replaced."
        ),
        SyncError::Protocol(message) if message.contains("sign in") => format!(
            "Sync needs a valid sign-in: {error}. Enter the PIN and use Sync now, or Sign in first. The open bill was not replaced."
        ),
        SyncError::Http { status: 401, .. } => format!(
            "Sync was rejected as unauthorized: {error}. Sign in again with the PIN. The open bill was not replaced."
        ),
        _ => format!(
            "Sync failed: {error}. Earlier operations may already have been applied; review pending and conflicts before retrying. The open bill was not replaced."
        ),
    };
    (text, StatusKind::Error)
}

fn sync_completion_status(outcome: &SyncOutcome) -> (String, StatusKind) {
    let server_seq = outcome
        .server_seq
        .map(|value| value.to_string())
        .unwrap_or_else(|| "unknown".into());
    let waiting = outcome.conflicts.len();
    let text = format!(
        "Sync complete: pushed {}, pulled {}, conflicts in this run {}; {waiting} conflict(s) now need review; server seq {server_seq}; pending {}. Remote changes are applied to local storage only; reopen or search bills to see updated copies. The open bill was not replaced.",
        outcome.summary.pushed, outcome.summary.pulled, outcome.summary.conflicts, outcome.pending
    );
    let kind = if waiting > 0 {
        StatusKind::Warning
    } else {
        StatusKind::Info
    };
    (text, kind)
}

fn retry_conflicts_status(applied: usize, skipped: usize) -> (String, StatusKind) {
    if applied == 0 && skipped == 0 {
        return (
            "No conflicts were waiting for retry. Nothing changed and no merge was attempted."
                .to_string(),
            StatusKind::Info,
        );
    }
    let kind = if skipped > 0 {
        StatusKind::Warning
    } else {
        StatusKind::Info
    };
    (
        format!(
            "Conflict retry applied {applied} pulled operation(s); {skipped} remain for manual review. Push-side conflicts cannot be applied automatically; no three-way merge was attempted."
        ),
        kind,
    )
}

fn conflict_revision_label(
    current_revision: Option<i64>,
    current_completed_revision: Option<i64>,
) -> String {
    let mut parts = Vec::new();
    if let Some(revision) = current_revision {
        parts.push(format!("server revision {revision}"));
    }
    if let Some(revision) = current_completed_revision {
        parts.push(format!("completed revision {revision}"));
    }
    parts.join(" · ")
}

fn sync_status_color(kind: StatusKind) -> Rgba {
    match kind {
        StatusKind::Info => theme::accent(),
        StatusKind::Warning => theme::warning(),
        StatusKind::Error => theme::danger(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jainam_inventory::sync_client::{SyncOutcome, SyncRunSummary};

    fn cached(session: SyncSession, pending: usize, conflicts: usize) -> SyncCachedState {
        SyncCachedState {
            session,
            pending,
            conflicts,
        }
    }

    #[test]
    fn prefill_keeps_saved_fields_and_defaults_the_device_name() {
        let prefill = prefill_sync_fields(
            Some("http://shop:8787".into()),
            Some("owner".into()),
            None,
            "Device-1234abcd",
        );
        assert_eq!(prefill.server, "http://shop:8787");
        assert_eq!(prefill.login, "owner");
        assert_eq!(prefill.device, "Device-1234abcd");

        let prefill = prefill_sync_fields(
            Some("http://shop:8787".into()),
            Some("owner".into()),
            Some("Front counter".into()),
            "Device-1234abcd",
        );
        assert_eq!(prefill.device, "Front counter");
    }

    #[test]
    fn blank_device_name_falls_back_without_persisting_a_guess() {
        assert_eq!(
            effective_device_name("   ", "Device-1234abcd"),
            "Device-1234abcd"
        );
        assert_eq!(effective_device_name("Counter 2", "Device-x"), "Counter 2");
    }

    #[test]
    fn token_session_distinguishes_signed_in_expired_and_signed_out() {
        assert_eq!(
            token_session(None, Some("999"), 100),
            SyncSession::SignedOut
        );
        assert_eq!(
            token_session(Some("   "), Some("999"), 100),
            SyncSession::SignedOut
        );
        assert_eq!(
            token_session(Some("token"), Some("101"), 100),
            SyncSession::SignedIn
        );
        assert_eq!(
            token_session(Some("token"), Some("100"), 100),
            SyncSession::Expired
        );
        assert_eq!(
            token_session(Some("token"), None, 100),
            SyncSession::Expired
        );
        assert_eq!(
            token_session(Some("token"), Some("not-a-time"), 100),
            SyncSession::Expired
        );
    }

    #[test]
    fn token_minutes_remaining_rounds_up_and_never_goes_negative() {
        assert_eq!(token_minutes_remaining(160_000, 100_000), 1);
        assert_eq!(token_minutes_remaining(220_000, 100_000), 2);
        assert_eq!(token_minutes_remaining(90_000, 100_000), 0);
    }

    #[test]
    fn nav_subtitle_reports_cached_state_without_extra_network_calls() {
        assert_eq!(
            sync_nav_subtitle("1234abcd", &cached(SyncSession::SignedOut, 0, 0)),
            "Device 1234abcd · Sync: signed out"
        );
        assert_eq!(
            sync_nav_subtitle("1234abcd", &cached(SyncSession::SignedIn, 0, 0)),
            "Device 1234abcd · Sync: signed in"
        );
        assert_eq!(
            sync_nav_subtitle("1234abcd", &cached(SyncSession::Expired, 3, 0)),
            "Device 1234abcd · Sync: token expired · 3 pending"
        );
        assert_eq!(
            sync_nav_subtitle("1234abcd", &cached(SyncSession::SignedIn, 1, 2)),
            "Device 1234abcd · Sync: signed in · 1 pending · 2 conflicts"
        );
        assert_eq!(
            sync_nav_subtitle("1234abcd", &cached(SyncSession::SignedOut, 0, 1)),
            "Device 1234abcd · Sync: signed out · 1 conflict"
        );
    }

    #[test]
    fn login_validation_requires_server_user_and_pin() {
        assert_eq!(
            validate_sync_login_fields("  ", "owner", "1234"),
            Err(SyncValidation::ServerRequired)
        );
        assert_eq!(
            validate_sync_login_fields("http://shop", " ", "1234"),
            Err(SyncValidation::LoginRequired)
        );
        assert_eq!(
            validate_sync_login_fields("http://shop", "owner", " "),
            Err(SyncValidation::PinRequired)
        );
        assert_eq!(
            validate_sync_login_fields("http://shop", "owner", "1234"),
            Ok(())
        );
    }

    #[test]
    fn sync_validation_does_not_require_a_pin_when_a_token_may_be_cached() {
        assert_eq!(validate_sync_request_fields("http://shop", "owner"), Ok(()));
        assert_eq!(
            validate_sync_request_fields("", "owner"),
            Err(SyncValidation::ServerRequired)
        );
        assert_eq!(
            validate_sync_request_fields("http://shop", ""),
            Err(SyncValidation::LoginRequired)
        );
    }

    #[test]
    fn conflict_revision_label_includes_only_revisions_that_exist() {
        assert_eq!(conflict_revision_label(None, None), "");
        assert_eq!(conflict_revision_label(Some(5), None), "server revision 5");
        assert_eq!(
            conflict_revision_label(None, Some(2)),
            "completed revision 2"
        );
        assert_eq!(
            conflict_revision_label(Some(5), Some(2)),
            "server revision 5 · completed revision 2"
        );
    }

    #[test]
    fn completion_status_reports_counts_and_never_claims_the_open_bill_was_replaced() {
        let outcome = SyncOutcome {
            summary: SyncRunSummary {
                pushed: 2,
                pulled: 1,
                conflicts: 0,
                cursor: 9,
            },
            server_seq: Some(9),
            pending: 4,
            conflicts: Vec::new(),
        };
        let (text, kind) = sync_completion_status(&outcome);
        assert_eq!(kind, StatusKind::Info);
        assert!(text.contains("pushed 2"));
        assert!(text.contains("pulled 1"));
        assert!(text.contains("server seq 9"));
        assert!(text.contains("pending 4"));
        assert!(text.contains("reopen or search bills"));
        assert!(text.contains("open bill was not replaced"));
    }

    #[test]
    fn completion_status_warns_when_conflicts_need_review() {
        let conflict = SyncConflictRecord {
            op_id: Uuid::new_v4(),
            kind: "edit".into(),
            payload_json: "{}".into(),
            reason: "stale revision".into(),
            created_at_ms: 1,
            document_id: None,
            current_revision: Some(7),
            current_completed_revision: None,
        };
        let outcome = SyncOutcome {
            summary: SyncRunSummary {
                pushed: 0,
                pulled: 0,
                conflicts: 1,
                cursor: 1,
            },
            server_seq: Some(1),
            pending: 0,
            conflicts: vec![conflict],
        };
        let (text, kind) = sync_completion_status(&outcome);
        assert_eq!(kind, StatusKind::Warning);
        assert!(text.contains("1 conflict(s) now need review"));
    }

    #[test]
    fn retry_status_is_honest_about_skipped_and_push_side_conflicts() {
        let (text, kind) = retry_conflicts_status(2, 1);
        assert_eq!(kind, StatusKind::Warning);
        assert!(text.contains("applied 2"));
        assert!(text.contains("1 remain"));
        assert!(text.contains("Push-side conflicts"));
        assert!(text.contains("no three-way merge"));

        let (text, kind) = retry_conflicts_status(0, 0);
        assert_eq!(kind, StatusKind::Info);
        assert!(text.contains("No conflicts were waiting"));
    }
}
