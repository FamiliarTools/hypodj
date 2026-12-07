//! The first-run window: shown instead of the player when no daemon is answering
//! and there is no config anywhere the daemon could read one
//! (`hypodj_setup::first_run_target`, the rule every
//! front shares). Stock libadwaita rows ask for the server, user and password; the
//! words of the plan, the refusal and the result are `hypodj-setup`'s, verbatim,
//! so djg says exactly what `djc setup` and dj-gui say. IO runs on std threads.

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use adw::prelude::*;
use gtk::glib;

use hypodj_setup::plan::{self, Plan};
use hypodj_setup::{Applied, OsKeyring, Password, SecretBackend, SetupError, SetupRequest, StoreChoice};
use hypodj_style::{Spoken, State};

const STORES: [StoreChoice; 3] = [StoreChoice::Auto, StoreChoice::Keyring, StoreChoice::File];

struct Setup {
    window: adw::ApplicationWindow,
    url: adw::EntryRow,
    user: adw::EntryRow,
    password: adw::PasswordEntryRow,
    store: adw::ComboRow,
    said: gtk::Label,
    test: gtk::Button,
    write: gtk::Button,
    plan: RefCell<Option<Plan>>,
    // The password Test used, kept with the plan: Write must apply that password,
    // not whatever the field holds now (an edit while Test is running would
    // otherwise arm a password that was never tested).
    tested_password: RefCell<Option<Password>>,
    // Bumped on every field change. A Test result is dropped when this has
    // moved on since the test was started, so a stale plan cannot come back.
    edit_gen: Cell<u64>,
    cfg: PathBuf,
    host: String,
    port: u16,
    keyring: Arc<dyn SecretBackend>,
}

fn paint(label: &gtk::Label, s: &Spoken) {
    label.set_text(&s.lines.join("\n"));
    for c in ["error", "accent", "dim-label"] {
        label.remove_css_class(c);
    }
    match s.state {
        State::Refused => label.add_css_class("error"),
        State::Live | State::Armed => label.add_css_class("accent"),
        State::Echo | State::Note => {}
    }
    label.set_visible(true);
}

/// A Test result is kept only when the fields have not changed since Test was pressed.
fn keep_test_result(started_gen: u64, current_gen: u64) -> bool {
    started_gen == current_gen
}

/// Write uses the password that was tested, never the field as it is now.
fn password_to_apply(tested: &Option<Password>) -> Option<&Password> {
    tested.as_ref()
}

impl Setup {
    fn request(&self) -> SetupRequest {
        SetupRequest {
            url: self.url.text().to_string(),
            username: self.user.text().to_string(),
            password: Password::new(self.password.text().to_string()),
            store: STORES[self.store.selected().min(2) as usize],
            config_path: self.cfg.clone(),
            mpd_bind: hypodj_setup::mpd_bind_for_front(&self.host, self.port),
            replace: false,
        }
    }

    fn rows(&self) -> [&gtk::Widget; 4] {
        [self.url.upcast_ref(), self.user.upcast_ref(), self.password.upcast_ref(), self.store.upcast_ref()]
    }

    fn set_rows_sensitive(&self, on: bool) {
        for w in self.rows() {
            w.set_sensitive(on);
        }
    }

    fn test(self: &Rc<Self>) {
        let req = self.request();
        let started = self.edit_gen.get();
        let tested = req.password.clone();
        let kr = self.keyring.clone();
        let (tx, rx) = async_channel::bounded(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(plan::prepare(&req, kr.as_ref()));
        });
        self.test.set_sensitive(false);
        self.write.set_sensitive(false);
        self.set_rows_sensitive(false);
        paint(&self.said, &Spoken::new(State::Note, vec!["Testing the connection to the server...".into()]));
        let me = self.clone();
        glib::spawn_future_local(async move {
            let res = rx.recv().await.unwrap_or_else(|_| {
                Err(SetupError::new(hypodj_setup::ErrorCode::ServerError, "the connection test stopped unexpectedly"))
            });
            me.set_rows_sensitive(true);
            me.test.set_sensitive(true);
            if !keep_test_result(started, me.edit_gen.get()) {
                return;
            }
            match res {
                Ok(p) => {
                    paint(&me.said, &p.spoken());
                    me.write.set_sensitive(p.armable());
                    *me.plan.borrow_mut() = Some(p);
                    *me.tested_password.borrow_mut() = Some(tested);
                }
                Err(e) => {
                    paint(&me.said, &e.spoken());
                    me.tested_password.borrow_mut().take();
                }
            }
        });
    }

    fn write(self: &Rc<Self>, host: String, port: u16, then: Rc<dyn Fn()>) {
        let Some(p) = self.plan.borrow().clone() else { return };
        let Some(pw) = password_to_apply(&self.tested_password.borrow()).cloned() else { return };
        let kr = self.keyring.clone();
        let (tx, rx) = async_channel::bounded::<Result<Applied, SetupError>>(1);
        std::thread::spawn(move || {
            let _ = tx.send_blocking(plan::apply(&p, &pw, kr.as_ref()));
        });
        self.write.set_sensitive(false);
        self.test.set_sensitive(false);
        let me = self.clone();
        glib::spawn_future_local(async move {
            match rx.recv().await {
                Ok(Ok(done)) => {
                    let mut s = done.spoken();
                    s.lines.push(format!("Waiting for hypodj on {host}:{port}; HypoDJ opens when it answers."));
                    paint(&me.said, &s);
                    for w in [me.url.upcast_ref::<gtk::Widget>(), me.user.upcast_ref(), me.password.upcast_ref(), me.store.upcast_ref()] {
                        w.set_sensitive(false);
                    }
                    let me2 = me.clone();
                    glib::timeout_add_seconds_local(1, move || {
                        let (h, p) = (host.clone(), port);
                        if hypodj_setup::daemon_up(&h, p) {
                            // Open the player BEFORE closing this window, or
                            // the app would see no window and quit in between.
                            then();
                            me2.window.close();
                            glib::ControlFlow::Break
                        } else {
                            glib::ControlFlow::Continue
                        }
                    });
                }
                Ok(Err(e)) => {
                    paint(&me.said, &e.spoken());
                    me.test.set_sensitive(true);
                }
                Err(_) => me.test.set_sensitive(true),
            }
        });
    }
}

/// Show the first-run window. `then` runs once the daemon answers after a
/// successful write (the caller opens the player there).
pub fn present(app: &adw::Application, cfg: PathBuf, host: String, port: u16, then: impl Fn() + 'static) {
    let url = adw::EntryRow::builder().title("Server address").build();
    url.set_input_purpose(gtk::InputPurpose::Url);
    let user = adw::EntryRow::builder().title("Username").build();
    let password = adw::PasswordEntryRow::builder().title("Password").build();
    let store = adw::ComboRow::builder()
        .title("Keep the password in")
        .model(&gtk::StringList::new(&[
            "The OS keyring, else a private file",
            "The OS keyring only",
            "A private file next to the config",
        ]))
        .build();
    let group = adw::PreferencesGroup::builder()
        .title("Connect your music server")
        .description(
            "No hypodj daemon is answering and there is no config yet. Give your OpenSubsonic \
             server (Navidrome, Gonic, ...); nothing is written until you choose Write.",
        )
        .build();
    for r in [url.upcast_ref::<gtk::Widget>(), user.upcast_ref(), password.upcast_ref(), store.upcast_ref()] {
        group.add(r);
    }
    let where_ = gtk::Label::builder()
        .label(format!("Config: {}", cfg.display()))
        .xalign(0.0)
        .wrap(true)
        .css_classes(["dim-label", "caption"])
        .build();
    let said = gtk::Label::builder().xalign(0.0).wrap(true).selectable(true).visible(false).build();
    let test = gtk::Button::with_label("Test");
    let write = gtk::Button::with_label("Write");
    write.add_css_class("suggested-action");
    write.set_sensitive(false);
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::End);
    buttons.append(&test);
    buttons.append(&write);
    let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
    body.set_margin_top(24);
    body.set_margin_bottom(24);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.append(&group);
    body.append(&where_);
    body.append(&buttons);
    body.append(&said);
    let clamp = adw::Clamp::builder().maximum_size(640).child(&body).build();
    let scroller = gtk::ScrolledWindow::builder().child(&clamp).vexpand(true).build();
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&scroller));
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("HypoDJ setup")
        .default_width(720)
        .default_height(640)
        .content(&view)
        .build();

    let s = Rc::new(Setup {
        window: window.clone(),
        url,
        user,
        password,
        store,
        said,
        test: test.clone(),
        write: write.clone(),
        plan: RefCell::new(None),
        tested_password: RefCell::new(None),
        edit_gen: Cell::new(0),
        cfg,
        host: host.clone(),
        port,
        keyring: Arc::new(OsKeyring),
    });
    // Any edit invalidates the echoed plan: Write must answer for what is shown.
    for e in [s.url.upcast_ref::<gtk::Editable>(), s.user.upcast_ref(), s.password.upcast_ref()] {
        let s2 = s.clone();
        e.connect_changed(move |_| {
            s2.edit_gen.set(s2.edit_gen.get().saturating_add(1));
            s2.plan.borrow_mut().take();
            s2.tested_password.borrow_mut().take();
            s2.write.set_sensitive(false);
        });
    }
    {
        let s2 = s.clone();
        s.store.connect_selected_notify(move |_| {
            s2.edit_gen.set(s2.edit_gen.get().saturating_add(1));
            s2.plan.borrow_mut().take();
            s2.tested_password.borrow_mut().take();
            s2.write.set_sensitive(false);
        });
    }
    {
        let s2 = s.clone();
        test.connect_clicked(move |_| s2.test());
    }
    let then: Rc<dyn Fn()> = Rc::new(then);
    {
        let s2 = s.clone();
        let (h, p) = (host.clone(), port);
        write.connect_clicked(move |_| s2.write(h.clone(), p, then.clone()));
    }
    window.present();
    screenshot_hook(&s);
}

/// Headless proof hook, the setup twin of `ui::screenshot_hook`: with
/// `DJG_SCREENSHOT=<png>` it fills the rows from `DJG_SETUP_URL` / `DJG_SETUP_USER`
/// and the password from the variable `DJG_SETUP_PASSWORD_ENV` names, presses Test,
/// and with `DJG_SETUP_WRITE=1` presses Write once the plan is armable; then renders
/// the window to the PNG after `DJG_SETTLE` seconds and quits.
fn screenshot_hook(s: &Rc<Setup>) {
    let Ok(path) = std::env::var("DJG_SCREENSHOT") else { return };
    if let Ok(u) = std::env::var("DJG_SETUP_URL") {
        s.url.set_text(&u);
    }
    if let Ok(u) = std::env::var("DJG_SETUP_USER") {
        s.user.set_text(&u);
    }
    if let Some(p) = std::env::var("DJG_SETUP_PASSWORD_ENV").ok().and_then(|v| std::env::var(v).ok()) {
        s.password.set_text(&p);
    }
    if std::env::var("DJG_SETUP_URL").is_ok() {
        let s2 = s.clone();
        glib::timeout_add_seconds_local_once(1, move || s2.test.emit_clicked());
    }
    let settle = std::env::var("DJG_SETTLE").ok().and_then(|v| v.parse().ok()).unwrap_or(6u32);
    if std::env::var("DJG_SETUP_WRITE").as_deref() == Ok("1") {
        let s2 = s.clone();
        glib::timeout_add_seconds_local_once(settle / 2, move || {
            if s2.write.is_sensitive() {
                s2.write.emit_clicked();
            }
        });
    }
    let s = s.clone();
    glib::timeout_add_seconds_local_once(settle, move || {
        let win = s.window.clone();
        let (w, h) = (win.width(), win.height());
        let paintable = gtk::WidgetPaintable::new(Some(&win));
        let snap = gtk::Snapshot::new();
        paintable.snapshot(&snap, w as f64, h as f64);
        if let (Some(node), Some(native)) = (snap.to_node(), win.native()) {
            let tex = native.renderer().expect("realized").render_texture(&node, None);
            if let Err(e) = tex.save_to_png(&path) {
                eprintln!("djg: screenshot failed: {e}");
            }
        }
        // Under the hook the proof wants this window, not the player after it.
        if std::env::var("DJG_SETUP_KEEP").is_err() {
            win.application().map(|a| a.quit());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_test_result_is_dropped_after_an_edit() {
        assert!(keep_test_result(3, 3));
        assert!(!keep_test_result(3, 4), "an edit while Test is running must drop the old result");
        assert!(!keep_test_result(0, 1));
    }

    #[test]
    fn write_uses_the_tested_password_not_the_field() {
        let tested = Password::new("the-tested-one");
        let held = Some(tested.clone());
        assert_eq!(password_to_apply(&held).map(Password::expose), Some("the-tested-one"));
        assert!(password_to_apply(&None).is_none(), "Write does nothing without a tested password");
        // A later field value is simply not consulted: there is no path from a
        // fresh string into password_to_apply.
        let _field = Password::new("typed-after-the-test");
        assert_eq!(password_to_apply(&held).unwrap().expose(), "the-tested-one");
    }
}
