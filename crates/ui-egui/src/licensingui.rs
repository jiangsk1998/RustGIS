//! Settings › License: the Keygate software license for this copy (desktop only).
//!
//! A license key is activated against the Keygate server, which returns a short-lived, signed
//! offline token: `base64url(payload) . base64url(signature)`, the Ed25519 signature covering the
//! first part and checked here against the key pinned in [`PUBKEY_HEX`]. The token is kept and
//! asked about again now and then to notice a revoked license. When the server can't be reached,
//! the last token keeps working until its expiry plus its grace days. Authorization never blocks
//! the app: it only says what the state is (the "notice, never block" choice).

use egui::Align2;
use serde_json::Value;

use crate::{RustGisApp, Slot};

/// The Keygate server this build talks to unless the user saved another (`license_server`).
const DEFAULT_SERVER: &str = "http://8.153.12.245:9000";
/// The Ed25519 public key (hex) whose signature makes a token genuine. Pinned: a server that
/// changes its key fails the check rather than being trusted blindly.
const PUBKEY_HEX: &str = "dee6f82cd4684c53e3866f3baae707a74cb5bc29718990ef7074c6e69b0d8d66";
/// The largest reply read from the server (a token and a little JSON).
const MAX_BYTES: usize = 256 * 1024;
/// Ask the server again no more often than this to notice a revoked license (24 hours).
const VERIFY_EVERY: i64 = 24 * 60 * 60;
/// How long an activated copy may go without a successful check and still use the AI Assistant:
/// the offline allowance. Past it the Assistant waits for an online check.
const OFFLINE_ALLOWANCE: i64 = 7 * 86_400;
/// The pref keys.
const PREF_KEY: &str = "license_key";
const PREF_TOKEN: &str = "license_token";
const PREF_SERVER: &str = "license_server";
const PREF_ID: &str = "license_identifier";
const PREF_VERIFIED: &str = "license_verified_at";
const PREF_PLAN: &str = "license_plan";

/// The license's state, worked out from the kept token and the clock (no network).
#[derive(Clone, Debug)]
pub enum Status {
    /// No key has been activated.
    NotActivated,
    /// The token is genuine and the license is usable.
    Active {
        /// When the license itself ends (Unix seconds).
        valid_until: i64,
        /// When the offline grace period ends (token expiry plus its grace days).
        grace_until: i64,
        /// The token's own expiry has passed: the server wasn't reached in time.
        in_grace: bool,
        plan: Option<String>,
    },
    /// The license (or its grace period) has run out.
    Expired { at: i64 },
    /// The server refused the key (revoked, unknown, wrong computer).
    Rejected(String),
    /// The kept token isn't genuine or names another computer.
    Invalid(String),
}

/// A parsed token's claims that matter here.
#[derive(Clone, Debug)]
struct Claims {
    /// The computer the token was issued to (`did`); empty when the server sent none.
    did: String,
    /// The token's expiry (Unix seconds): when the server should be asked again.
    exp: i64,
    /// The license's end (Unix seconds), when the server named one.
    vun: i64,
    /// The grace days the license allows past `exp` while offline.
    grc: i64,
}

/// What a background request is asking the server.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Activate,
    Verify,
    Deactivate,
}

/// A request on its own thread; its reply lands in `slot`.
struct Pending {
    what: Op,
    /// An automatic check (a failure is kept quiet: the token still works).
    quiet: bool,
    slot: Slot<Result<(u16, Vec<u8>), String>>,
}

/// The License window and what this copy knows about its license.
#[derive(Default)]
pub struct LicenseState {
    pub open: bool,
    /// Whether the desktop shell enforces the license (the AI Assistant needs a current one).
    /// Tests that drive the app directly never turn it on, so their copies stay unaffected.
    enforced: bool,
    /// The license server, without a trailing slash.
    server: String,
    /// This computer's stable identifier, sent with every request.
    identifier: String,
    /// The key the user typed, before activating (and the active key, to show).
    pub key_input: String,
    /// The activated license key.
    key: Option<String>,
    /// The signed offline token.
    token: Option<String>,
    /// The token's claims, verified once when the token is set.
    claims: Option<Claims>,
    /// Why the token failed its check, when it did.
    invalid: Option<String>,
    /// The plan's name, from the last good reply.
    plan: Option<String>,
    /// When the server last confirmed the license (Unix seconds). A failed check never moves it:
    /// it measures the offline allowance.
    verified_at: Option<i64>,
    /// When the server was last asked, whether it answered or not (Unix seconds): the retry
    /// interval.
    last_ask: Option<i64>,
    /// A quiet verify is due so the plan's name shows after an activation.
    plan_due: bool,
    /// The server refused the key (revoked, unknown): shown until a good activation.
    rejected: Option<String>,
    /// A request in flight.
    pending: Option<Pending>,
    /// The last thing an action said, for the window (text, is_error).
    message: Option<(String, bool)>,
}

impl LicenseState {
    /// The license's state now, from the verified token and the clock.
    pub fn status(&self) -> Status {
        if let Some(reason) = &self.rejected {
            return Status::Rejected(reason.clone());
        }
        if self.token.is_none() {
            return Status::NotActivated;
        }
        if let Some(why) = &self.invalid {
            return Status::Invalid(why.clone());
        }
        let Some(c) = &self.claims else {
            return Status::Invalid("the license token wasn't read".into());
        };
        let now = unix_now();
        let grace_until = c.exp.saturating_add(c.grc.max(0).saturating_mul(86_400));
        if c.vun > 0 && now > c.vun {
            return Status::Expired { at: c.vun };
        }
        if now > grace_until {
            return Status::Expired { at: grace_until };
        }
        let valid_until = if c.vun > 0 { c.vun } else { grace_until };
        Status::Active { valid_until, grace_until, in_grace: now > c.exp, plan: self.plan.clone() }
    }

    /// Whether a request is in flight.
    pub fn busy(&self) -> bool {
        self.pending.is_some()
    }

    fn activate(&mut self, ctx: &egui::Context, key: String) {
        let url = format!("{}/api/v1/license/activate", self.server);
        self.spawn(ctx, Op::Activate, url, key, false);
    }

    fn start_verify(&mut self, ctx: &egui::Context, quiet: bool) {
        let Some(key) = self.key.clone() else { return };
        self.plan_due = false;
        let url = format!("{}/api/v1/license/verify", self.server);
        self.spawn(ctx, Op::Verify, url, key, quiet);
    }

    fn deactivate(&mut self, ctx: &egui::Context) {
        let Some(key) = self.key.clone() else { return };
        let url = format!("{}/api/v1/license/deactivate", self.server);
        self.spawn(ctx, Op::Deactivate, url, key, false);
    }

    /// Sends `key` to `url` on a thread, its reply landing in `pending`.
    fn spawn(&mut self, ctx: &egui::Context, what: Op, url: String, key: String, quiet: bool) {
        if self.pending.is_some() {
            return;
        }
        self.last_ask = Some(unix_now());
        let body = serde_json::json!({"license_key": key, "identifier": self.identifier});
        let slot: Slot<Result<(u16, Vec<u8>), String>> = Slot::default();
        let out = slot.clone();
        let ctx = ctx.clone();
        let started = std::thread::Builder::new().name("rustgis-license".into()).spawn(move || {
            let r = post_json(&url, &body);
            if let Ok(mut s) = out.lock() {
                *s = Some(r);
            }
            ctx.request_repaint();
        });
        // A thread the system refuses costs the check, not the window: the reply slot says so,
        // as a failed request would.
        if let Err(e) = started
            && let Ok(mut s) = slot.lock()
        {
            *s = Some(Err(format!("couldn't start the check: {e}")));
        }
        self.pending = Some(Pending { what, quiet, slot });
    }

    /// Verifies `self.token` once, keeping its claims (or why it failed).
    fn refresh_claims(&mut self) {
        self.claims = None;
        self.invalid = None;
        let Some(token) = self.token.clone() else { return };
        match verify_token(&token) {
            Ok(c) => {
                if !c.did.is_empty() && c.did != self.identifier {
                    self.invalid = Some("the token names another computer".into());
                } else {
                    self.claims = Some(c);
                }
            }
            Err(e) => self.invalid = Some(e),
        }
    }
}

/// Reads the saved license (called once, from [`RustGisApp::with_services`]).
pub fn load(app: &mut RustGisApp) {
    let (server, id, key, token, verified, plan) = {
        let get = |k: &str| app.services.load_pref.as_ref().and_then(|f| f(k));
        (
            get(PREF_SERVER),
            get(PREF_ID),
            get(PREF_KEY),
            get(PREF_TOKEN),
            get(PREF_VERIFIED).and_then(|v| v.trim().parse::<i64>().ok()),
            get(PREF_PLAN),
        )
    };
    app.license.server =
        server.map(|s| s.trim().trim_end_matches('/').to_string()).filter(|s| is_server(s)).unwrap_or_else(|| DEFAULT_SERVER.to_string());
    match id.filter(|v| !v.trim().is_empty()) {
        Some(id) => app.license.identifier = id.trim().to_string(),
        None => {
            let id = device_id();
            app.license.identifier = id.clone();
            app.save_pref(PREF_ID, &id);
        }
    }
    app.license.key = key.filter(|v| !v.trim().is_empty());
    app.license.token = token.filter(|v| !v.trim().is_empty());
    app.license.verified_at = verified;
    app.license.plan = plan.filter(|v| !v.trim().is_empty());
    app.license.key_input = app.license.key.clone().unwrap_or_default();
    app.license.refresh_claims();
}

/// Draws the License window and keeps the token fresh. The start-up prompt is
/// [`startup_prompt`], called by the desktop shell, so tests that render the app stay unaffected.
pub fn show(app: &mut RustGisApp, ctx: &egui::Context) {
    // A request finished: apply what it says.
    let done = app.license.pending.as_ref().and_then(|p| p.slot.lock().ok().and_then(|mut s| s.take().map(|r| (p.what, p.quiet, r))));
    if let Some((what, quiet, res)) = done {
        app.license.pending = None;
        handle(app, what, quiet, res);
    }

    // Ask the server again now and then to notice a revoked license; never blocking, and a
    // failure just leaves the kept token in force.
    if app.license.pending.is_none()
        && let Status::Active { .. } = app.license.status()
        && (app.license.plan_due || app.license.last_ask.is_none_or(|t| unix_now().saturating_sub(t) >= VERIFY_EVERY))
    {
        app.license.start_verify(ctx, true);
    }

    if !app.license.open {
        return;
    }
    let status = app.license.status();
    let mut open = true;
    let mut action: Option<Op> = None;
    egui::Window::new(tl!("License"))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .pivot(Align2::CENTER_CENTER)
        .default_pos(ctx.content_rect().center())
        .show(ctx, |ui| {
            ui.set_width(440.0);
            status_line(ui, &status);
            ui.add_space(6.0);

            if let Status::Active { valid_until, grace_until, in_grace, .. } = &status {
                ui.label(crate::i18n::fmt(
                    "This copy's license is valid for {days} more days.",
                    &[("days", &days_left(*valid_until).to_string())],
                ));
                if *in_grace {
                    ui.label(
                        egui::RichText::new(crate::i18n::fmt(
                            "The license server couldn't be reached. The license keeps working for {days} more days (grace period).",
                            &[("days", &days_left(*grace_until).to_string())],
                        ))
                        .color(ui.visuals().warn_fg_color),
                    );
                }
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    if ui.add_enabled(!app.license.busy(), egui::Button::new(tl!("Verify Now"))).clicked() {
                        action = Some(Op::Verify);
                    }
                    if ui.add_enabled(!app.license.busy(), egui::Button::new(tl!("Deactivate"))).clicked() {
                        action = Some(Op::Deactivate);
                    }
                });
            }

            if !matches!(status, Status::Active { .. }) {
                ui.label(crate::i18n::fmt("This computer: {id}", &[("id", &short_id(&app.license.identifier))]));
                ui.add_space(6.0);
                // The server is only for private deployments: keep it out of sight unless asked.
                egui::CollapsingHeader::new(tl!("Advanced")).default_open(false).show(ui, |ui| {
                    let server_label = ui.label(tl!("License server"));
                    ui.add(egui::TextEdit::singleline(&mut app.license.server).desired_width(f32::INFINITY)).labelled_by(server_label.id);
                });
                ui.add_space(4.0);
                let key_label = ui.label(tl!("License key"));
                ui.add(egui::TextEdit::singleline(&mut app.license.key_input).desired_width(f32::INFINITY).hint_text("HUAGIS-…"))
                    .labelled_by(key_label.id);
                ui.add_space(6.0);
                let can_activate = !app.license.busy() && !app.license.key_input.trim().is_empty();
                if ui.add_enabled(can_activate, egui::Button::new(tl!("Activate"))).clicked() {
                    action = Some(Op::Activate);
                }
            }

            if app.license.busy() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(tl!("Contacting the license server…"));
                });
            }
            if let Some((text, error)) = &app.license.message {
                ui.add_space(4.0);
                if *error {
                    ui.colored_label(ui.visuals().error_fg_color, text);
                } else {
                    ui.label(text);
                }
            }
            ui.add_space(6.0);
            ui.label(
                egui::RichText::new(tl!("Authorization never blocks HuaGIS: an inactive license only shows a notice.")).small().weak(),
            );
        });
    app.license.open = open;

    match action {
        Some(Op::Activate) => {
            let key = app.license.key_input.trim().to_string();
            if !key.is_empty() {
                app.license.activate(ctx, key);
            }
        }
        Some(Op::Verify) => app.license.start_verify(ctx, false),
        Some(Op::Deactivate) => app.license.deactivate(ctx),
        None => {}
    }
}

/// The start-up prompt (the desktop shell calls it once, after `with_services`): a non-blocking
/// notice, and the window once when there's no usable license (so the way to activate is in
/// sight).
pub fn startup_prompt(app: &mut RustGisApp) {
    // The desktop shell is the one place that enforces the license; tests that drive the app
    // directly never call this.
    app.license.enforced = true;
    match app.license.status() {
        Status::Active { in_grace: false, .. } => {}
        Status::Active { in_grace: true, grace_until, .. } => {
            app.session.notify(
                crate::i18n::fmt(
                    "HuaGIS license: the server couldn't be reached; the license is in its grace period ({days} days left).",
                    &[("days", &days_left(grace_until).to_string())],
                ),
                false,
            );
        }
        _ => {
            app.session.notify(tl!("HuaGIS license: not activated. Open Settings › License to activate this copy.").to_string(), false);
            app.license.open = true;
        }
    }
}

/// Why the AI Assistant can't be used on this copy, or `None` when it can: the license is active
/// and the server confirmed it within [`OFFLINE_ALLOWANCE`]. An inactive or unconfirmed license
/// leaves everything else in HuaGIS working; only the Assistant waits.
pub fn assistant_blocks(app: &RustGisApp) -> Option<String> {
    if !app.license.enforced {
        return None;
    }
    match app.license.status() {
        Status::Active { .. } => match app.license.verified_at {
            Some(at) if unix_now().saturating_sub(at) <= OFFLINE_ALLOWANCE => None,
            _ => Some(
                tl!("The AI Assistant needs an online license check: connect to the internet, then verify in Settings › License.")
                    .to_string(),
            ),
        },
        Status::NotActivated => {
            Some(tl!("The AI Assistant needs an activated HuaGIS license. Open Settings › License to activate this copy.").to_string())
        }
        Status::Expired { .. } => {
            Some(tl!("The AI Assistant is unavailable: the HuaGIS license has expired. Open Settings › License to renew it.").to_string())
        }
        Status::Rejected(reason) => Some(crate::i18n::fmt(
            "The AI Assistant is unavailable: the license server refused this copy's license ({reason}).",
            &[("reason", reason.as_str())],
        )),
        Status::Invalid(why) => {
            Some(crate::i18n::fmt("The AI Assistant is unavailable: the kept license can't be trusted ({why}).", &[("why", why.as_str())]))
        }
    }
}

/// Applies a finished request's reply to the state.
fn handle(app: &mut RustGisApp, what: Op, quiet: bool, res: Result<(u16, Vec<u8>), String>) {
    let (code, body) = match res {
        Ok(ok) => ok,
        Err(e) => {
            // A failed check still waits its interval before trying again (otherwise an offline
            // launch would ask every frame). It never moves `verified_at`, which measures the
            // offline allowance.
            if what == Op::Verify {
                app.license.last_ask = Some(unix_now());
            }
            if !quiet {
                app.license.message = Some((crate::i18n::fmt("Couldn't reach the license server: {error}", &[("error", &e)]), true));
            }
            return;
        }
    };
    let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let success = v.get("success").and_then(Value::as_bool).unwrap_or(false);
    if success {
        match what {
            Op::Deactivate => {
                app.license.key = None;
                app.license.token = None;
                app.license.claims = None;
                app.license.invalid = None;
                app.license.rejected = None;
                app.license.plan = None;
                app.license.verified_at = None;
                persist(app);
                app.license.message = Some((tl!("License deactivated on this computer.").to_string(), false));
            }
            Op::Activate | Op::Verify => {
                let data = v.get("data").cloned().unwrap_or(Value::Null);
                let token = data.get("token").and_then(Value::as_str).map(str::to_string);
                let plan = data.get("plan_name").and_then(Value::as_str).map(str::to_string);
                match token {
                    Some(tok) => match verify_token(&tok) {
                        Ok(c) if c.did.is_empty() || c.did == app.license.identifier => {
                            app.license.token = Some(tok);
                            app.license.claims = Some(c);
                            app.license.invalid = None;
                            app.license.rejected = None;
                            // A successful reply is server contact, so it starts the offline
                            // allowance. The activation reply carries no plan name, only verify
                            // does: a verify is due straight away (a quiet one) so the plan
                            // name shows at once.
                            app.license.verified_at = Some(unix_now());
                            app.license.plan_due = what == Op::Activate;
                            if let Some(p) = plan {
                                app.license.plan = Some(p);
                            }
                            if what == Op::Activate {
                                app.license.key = Some(app.license.key_input.trim().to_string());
                            }
                            persist(app);
                            app.license.message = Some((tl!("License is active.").to_string(), false));
                        }
                        Ok(_) => {
                            app.license.message = Some((tl!("The server issued a token for another computer.").to_string(), true));
                        }
                        Err(e) => {
                            app.license.message =
                                Some((crate::i18n::fmt("The license token failed its signature check: {error}", &[("error", &e)]), true));
                        }
                    },
                    None => {
                        app.license.message = Some((tl!("The server's reply held no license token.").to_string(), true));
                    }
                }
            }
        }
        return;
    }
    // `success: false`: the server's error object.
    let err = v.get("error");
    let err_code = err.and_then(|e| e.get("code")).and_then(Value::as_str).unwrap_or_default();
    let err_msg = err.and_then(|e| e.get("message")).and_then(Value::as_str).unwrap_or_default();
    let reason = if err_msg.is_empty() {
        if err_code.is_empty() { format!("HTTP {code}") } else { err_code.to_string() }
    } else {
        err_msg.to_string()
    };
    match what {
        // The server refusing a kept key (revoked, unknown, expired) means it must no longer be
        // trusted. Other failures (a server hiccup) leave the kept token in force.
        Op::Verify if refused(code, err_code) => {
            app.license.rejected = Some(if err_code.is_empty() { reason.clone() } else { format!("{err_code}: {reason}") });
            app.license.token = None;
            app.license.claims = None;
            app.license.verified_at = None;
            persist(app);
            let notice = crate::i18n::fmt("HuaGIS license: the server refused this copy's license ({reason}).", &[("reason", &reason)]);
            app.session.notify(notice, true);
            app.license.message = Some((tl!("The license server refused the license.").to_string(), true));
        }
        _ => {
            if what == Op::Verify {
                app.license.last_ask = Some(unix_now());
            }
            app.license.message = Some((crate::i18n::fmt("The license server refused: {reason}", &[("reason", &reason)]), true));
        }
    }
}

/// Whether a reply means the server no longer accepts the key (as opposed to a transient error).
fn refused(status: u16, err_code: &str) -> bool {
    matches!(status, 401 | 403 | 404) || ["REVOKED", "NOT_FOUND", "EXPIRED"].iter().any(|c| err_code.contains(c))
}

/// Saves what this copy knows, so the next run keeps it.
fn persist(app: &RustGisApp) {
    let s = &app.license;
    app.save_pref(PREF_SERVER, &s.server);
    app.save_pref(PREF_ID, &s.identifier);
    app.save_pref(PREF_KEY, s.key.as_deref().unwrap_or_default());
    app.save_pref(PREF_TOKEN, s.token.as_deref().unwrap_or_default());
    app.save_pref(PREF_VERIFIED, &s.verified_at.map(|v| v.to_string()).unwrap_or_default());
    app.save_pref(PREF_PLAN, s.plan.as_deref().unwrap_or_default());
}

/// The status line, colored by what it says.
fn status_line(ui: &mut egui::Ui, status: &Status) {
    let (text, color) = match status {
        Status::NotActivated => (tl!("Not activated").to_string(), ui.visuals().warn_fg_color),
        Status::Active { .. } => (tl!("Active").to_string(), active_color(ui)),
        Status::Expired { .. } => (tl!("Expired").to_string(), ui.visuals().error_fg_color),
        Status::Rejected(_) => (tl!("Rejected").to_string(), ui.visuals().error_fg_color),
        Status::Invalid(_) => (tl!("Invalid").to_string(), ui.visuals().error_fg_color),
    };
    ui.horizontal(|ui| {
        ui.label(egui::RichText::new(tl!("License status")).strong());
        ui.label(egui::RichText::new(text).color(color));
    });
    let detail = match status {
        Status::NotActivated => Some(crate::i18n::fmt("Enter the key you were given to activate this copy.", &[])),
        Status::Active { plan: Some(p), .. } => Some(crate::i18n::fmt("Plan: {plan}", &[("plan", p)])),
        Status::Expired { at } => Some(crate::i18n::fmt(
            "The license ran out {days} days ago. Activate a new key to continue.",
            &[("days", &days_left(*at).saturating_neg().to_string())],
        )),
        Status::Rejected(reason) => Some(crate::i18n::fmt("The server refused this key: {reason}", &[("reason", reason)])),
        Status::Invalid(why) => Some(crate::i18n::fmt("The kept token can't be trusted: {why}", &[("why", why)])),
        Status::Active { .. } => None,
    };
    if let Some(detail) = detail {
        ui.label(egui::RichText::new(detail).small().weak());
    }
}

/// The theme's accent color, or the default link color when it isn't set.
fn active_color(ui: &egui::Ui) -> egui::Color32 {
    ui.visuals().hyperlink_color
}

// --- Token and network helpers -------------------------------------------------------------

/// Verifies a Keygate token and returns its claims.
fn verify_token(token: &str) -> Result<Claims, String> {
    use base64::Engine;
    let (payload_b64, sig_b64) = token.split_once('.').ok_or("not a Keygate token")?;
    if sig_b64.contains('.') {
        return Err("a Keygate token has two parts".into());
    }
    let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64.trim_end_matches('='))
        .map_err(|_| "the token's signature isn't base64url".to_string())?;
    let pubkey = hex_decode(PUBKEY_HEX).ok_or("the pinned public key is malformed")?;
    let pk = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, &pubkey);
    // The signature covers the base64url-encoded payload string, exactly as sent.
    pk.verify(payload_b64.as_bytes(), &sig).map_err(|_| "the token's signature is invalid".to_string())?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload_b64.trim_end_matches('='))
        .map_err(|_| "the token's payload isn't base64url".to_string())?;
    let v: Value = serde_json::from_slice(&raw).map_err(|_| "the token's payload isn't JSON".to_string())?;
    let int = |key: &str| v.get(key).and_then(Value::as_i64).unwrap_or(0);
    Ok(Claims {
        did: v.get("did").and_then(Value::as_str).unwrap_or_default().to_string(),
        exp: int("exp"),
        vun: int("vun"),
        grc: int("grc"),
    })
}

/// Sends `body` as JSON to `url`, returning the status and body whatever the status.
fn post_json(url: &str, body: &Value) -> Result<(u16, Vec<u8>), String> {
    use std::io::Read;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(20)))
        .timeout_per_read(Some(std::time::Duration::from_secs(20)))
        .http_status_as_error(false)
        .max_redirects(0)
        .tls_config(rustgis_engine::data::http::tls_config())
        .build()
        .into();
    let payload = serde_json::to_string(body).map_err(|e| e.to_string())?;
    let ua = concat!("HuaGIS/", env!("CARGO_PKG_VERSION"));
    let mut resp = agent
        .post(url)
        .header("Content-Type", "application/json")
        .header("User-Agent", ua)
        .send(payload.as_bytes())
        .map_err(|e| e.to_string())?;
    let status = resp.status().as_u16();
    let mut buf = Vec::new();
    resp.body_mut().with_config().limit(MAX_BYTES as u64).reader().read_to_end(&mut buf).map_err(|e| e.to_string())?;
    Ok((status, buf))
}

/// Whether `s` looks like an http(s) server address.
fn is_server(s: &str) -> bool {
    let s = s.trim();
    (s.starts_with("https://") || s.starts_with("http://")) && s.len() > "https://".len()
}

/// A hex SHA-256 of this computer's machine-id (or host and user) as the device identifier.
fn device_id() -> String {
    use sha2::{Digest, Sha256};
    let mut seed = String::new();
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(text) = std::fs::read_to_string(path) {
            let t = text.trim();
            if !t.is_empty() {
                seed.push_str(t);
                break;
            }
        }
    }
    if seed.is_empty() {
        for key in ["COMPUTERNAME", "HOSTNAME", "USERNAME", "USER"] {
            if let Ok(v) = std::env::var(key)
                && !v.trim().is_empty()
            {
                seed.push_str(&v);
                seed.push('|');
            }
        }
    }
    if seed.is_empty() {
        // Nothing stable to read: a value computed once and then kept with the preferences.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        seed = format!("hua-{}-{nanos}", std::process::id());
    }
    let digest = Sha256::digest(seed.as_bytes());
    digest.iter().take(16).map(|b| format!("{b:02x}")).collect::<Vec<_>>().concat()
}

/// Decodes lowercase or uppercase hex; `None` when it isn't even, valid hex.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let hi = (bytes.get(i).copied()? as char).to_digit(16)?;
        let lo = (bytes.get(i + 1).copied()? as char).to_digit(16)?;
        out.push((hi * 16 + lo) as u8);
        i += 2;
    }
    Some(out)
}

/// Whole days until `ts` (rounded up), negative once it has passed.
fn days_left(ts: i64) -> i64 {
    let d = ts.saturating_sub(unix_now());
    if d <= 0 { d / 86_400 } else { (d + 86_399) / 86_400 }
}

/// The device identifier, shortened for display.
fn short_id(id: &str) -> String {
    id.chars().take(16).collect()
}

/// Seconds since the Unix epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An enforced app with an active license last confirmed `days` ago (`None`: never).
    fn licensed(days: Option<i64>) -> RustGisApp {
        let mut app = RustGisApp::with_sample();
        app.license.enforced = true;
        app.license.token = Some("token".into());
        app.license.claims = Some(Claims { did: String::new(), exp: unix_now() + 30 * 86_400, vun: 0, grc: 0 });
        app.license.verified_at = days.map(|d| unix_now() - d * 86_400);
        app
    }

    #[test]
    fn the_assistant_needs_a_license_confirmed_within_seven_days() {
        let mut app = RustGisApp::with_sample();
        app.license.enforced = true;
        // Nothing activated: the Assistant is refused and hidden, with the way to activate.
        assert!(assistant_blocks(&app).is_some_and(|w| w.contains("activate")));
        assert!(crate::extensionsui::hidden(&app, "ui.pane.assistant"));
        assert!(app.run("ui.pane.assistant", Value::Null).is_err());

        // A check six days ago covers it; eight days ago is past the offline allowance.
        assert_eq!(assistant_blocks(&licensed(Some(6))), None);
        let stale = licensed(Some(8));
        assert!(assistant_blocks(&stale).is_some_and(|w| w.contains("online")));
        assert!(crate::extensionsui::hidden(&stale, "ui.pane.assistant"));

        // A shell that doesn't enforce the license (tests, the browser) leaves it alone.
        let mut off = licensed(Some(8));
        off.license.enforced = false;
        assert_eq!(assistant_blocks(&off), None);
    }
}
