//! Support HypoDJ, Send Feedback and the one unasked mention, in libadwaita.
//! Design: `docs/design/support-and-feedback.md`. Every word is
//! `hypodj_client::support::copy`; every decision is `hypodj_app::support`.
//!
//! Nothing here transmits: the pay links and the finished draft go to the
//! person's own browser or mail app through `xdg-open`, and the draft only after
//! they confirm.

use std::rc::Rc;

use adw::prelude::*;
use gtk::{gio, glib};

use hypodj_app::support as app_support;
use hypodj_client::feedback;
use hypodj_client::support::copy::{self, gui};

use crate::ui::App;
use crate::worker::Req;

/// The one mention: a stock-looking bar under the header bar, revealed only at a
/// resting moment. Not an `AdwBanner`: the design wants two actions and a close,
/// and a banner carries one button. It never times out on the person.
pub struct Mention {
    pub revealer: gtk::Revealer,
    pub tell: gtk::Button,
    pub support: gtk::Button,
    pub close: gtk::Button,
}

pub fn mention_bar() -> Mention {
    let title = gtk::Label::new(Some(gui::MENTION_TITLE));
    title.add_css_class("heading");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    let tell = gtk::Button::with_label(gui::MENTION_TELL);
    tell.add_css_class("flat");
    let support = gtk::Button::with_label(gui::MENTION_SUPPORT);
    support.add_css_class("suggested-action");
    let close = gtk::Button::from_icon_name("window-close-symbolic");
    close.add_css_class("flat");
    close.add_css_class("circular");
    close.set_tooltip_text(Some(gui::CLOSE));
    close.update_property(&[gtk::accessible::Property::Label(gui::CLOSE)]);
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    row.set_margin_start(12);
    row.set_margin_end(6);
    row.set_margin_top(6);
    row.set_margin_bottom(6);
    row.append(&title);
    row.append(&tell);
    row.append(&support);
    row.append(&close);
    let bar = gtk::Box::new(gtk::Orientation::Vertical, 0);
    bar.append(&row);
    bar.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
    let revealer = gtk::Revealer::builder()
        .transition_type(gtk::RevealerTransitionType::SlideDown)
        .transition_duration(hypodj_style::tokens().motion.pause_ms as u32)
        .child(&bar)
        .build();
    Mention { revealer, tell, support, close }
}

/// Wire the menu actions, the mention's buttons and the re-check timer.
pub fn install(ui: &Rc<App>, app: &adw::Application) {
    let support = gio::ActionEntry::builder("support")
        .activate({
            let ui = ui.clone();
            move |_: &adw::Application, _, _| show_support(&ui)
        })
        .build();
    let fb = gio::ActionEntry::builder("feedback")
        .activate({
            let ui = ui.clone();
            move |_: &adw::Application, _, _| ask_feedback(&ui)
        })
        .build();
    app.add_action_entries([support, fb]);
    {
        let ui = ui.clone();
        ui.mention.tell.clone().connect_clicked(move |_| {
            ui.hide_mention();
            ask_feedback(&ui);
        });
    }
    {
        let ui = ui.clone();
        ui.mention.support.clone().connect_clicked(move |_| {
            ui.hide_mention();
            show_support(&ui);
        });
    }
    {
        let ui = ui.clone();
        ui.mention.close.clone().connect_clicked(move |_| ui.hide_mention());
    }
    // The 60 s floor can pass with no snapshot arriving (the music already over):
    // look again now and then. Cheap and pure; it writes only when it shows.
    let ui = ui.clone();
    glib::timeout_add_seconds_local(10, move || {
        ui.consider_mention();
        glib::ControlFlow::Continue
    });
}

impl App {
    /// A text field (the ask entry, the search entry, a draft) has focus.
    fn typing(&self) -> bool {
        gtk::prelude::GtkWindowExt::focus(&self.window)
            .is_some_and(|w| w.is::<gtk::Text>() || w.is::<gtk::TextView>())
    }

    /// Show the mention if this is the moment, and retire it in the same motion:
    /// shown once, whatever the person does next.
    pub fn consider_mention(&self) {
        if self.mention.revealer.reveals_child() {
            return;
        }
        let open = self.opened.elapsed().as_secs();
        if self.asker.borrow().should_mention(open, self.typing()) {
            self.asker.borrow_mut().retire(app_support::today());
            self.mention.revealer.set_reveal_child(true);
        }
    }

    pub fn hide_mention(&self) {
        self.mention.revealer.set_reveal_child(false);
    }

    /// A snapshot: count the listening day, and take the mention down the moment
    /// anything plays (it is already retired; this only clears the screen).
    pub fn support_snapshot(&self, now: &hypodj_client::model::NowPlaying, queue_len: usize) {
        self.asker.borrow_mut().snapshot(now, queue_len, app_support::today());
        if !app_support::stopped_and_done(now, queue_len) {
            self.hide_mention();
        } else {
            self.consider_mention();
        }
    }
}

pub(crate) fn dialog(title: &str, body: &impl IsA<gtk::Widget>, width: i32) -> adw::Dialog {
    let header = adw::HeaderBar::new();
    let tv = adw::ToolbarView::new();
    tv.add_top_bar(&header);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .propagate_natural_height(true)
        .child(body)
        .build();
    tv.set_content(Some(&scroll));
    adw::Dialog::builder().title(title).content_width(width).child(&tv).build()
}

pub(crate) fn column() -> gtk::Box {
    let col = gtk::Box::new(gtk::Orientation::Vertical, 18);
    col.set_margin_top(12);
    col.set_margin_bottom(24);
    col.set_margin_start(18);
    col.set_margin_end(18);
    col
}

fn link_row(title: &str, url: &'static str) -> adw::ActionRow {
    let r = adw::ActionRow::builder()
        .title(title)
        .subtitle(url.trim_start_matches("https://"))
        .activatable(true)
        .build();
    r.add_suffix(&gtk::Image::from_icon_name("adw-external-link-symbolic"));
    r.connect_activated(move |_| {
        let _ = app_support::open_uri(url);
    });
    r
}

/// The Support HypoDJ dialog: the page in pieces, the two links, feedback, and
/// the honour-system button (or, for a supporter, thanks and its undo).
pub fn show_support(ui: &Rc<App>) {
    let col = column();
    let supporter = ui.asker.borrow().is_supporter();
    let intro = gtk::Label::new(Some(if supporter { gui::SUPPORTER_INTRO } else { gui::PAGE_INTRO }));
    intro.set_wrap(true);
    intro.set_xalign(0.0);
    col.append(&intro);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    if supporter {
        list.append(&adw::ActionRow::builder().title(gui::PORTAL).subtitle(gui::PORTAL_WHERE).build());
    } else {
        list.append(&link_row(gui::PAY_ONCE, gui::PAY_ONCE_URL));
        list.append(&link_row(gui::MONTHLY, gui::MONTHLY_URL));
    }
    let fb_row = adw::ActionRow::builder().title(gui::MENU_FEEDBACK).activatable(true).build();
    fb_row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    list.append(&fb_row);
    col.append(&list);
    if !supporter {
        let note = gtk::Label::new(Some(gui::VENDOR_NOTE));
        note.add_css_class("dim-label");
        note.add_css_class("caption");
        note.set_wrap(true);
        note.set_xalign(0.0);
        col.append(&note);
    }
    let honour = gtk::Button::with_label(if supporter { gui::FORGET } else { gui::I_SUPPORT });
    honour.add_css_class("pill");
    honour.set_halign(gtk::Align::Center);
    col.append(&honour);
    let d = dialog(gui::MENU_SUPPORT, &col, 460);
    {
        let (ui, d) = (ui.clone(), d.clone());
        fb_row.connect_activated(move |_| {
            d.close();
            ask_feedback(&ui);
        });
    }
    {
        let (ui, d) = (ui.clone(), d.clone());
        honour.connect_clicked(move |_| {
            let today = app_support::today();
            let now_supporter = ui.asker.borrow().is_supporter();
            if now_supporter {
                ui.asker.borrow_mut().forget_supporter(today);
                ui.say(copy::FORGOTTEN);
            } else {
                ui.asker.borrow_mut().mark_supporter(today);
                ui.hide_mention();
                ui.say(copy::THANKS);
            }
            d.close();
        });
    }
    d.present(Some(&ui.window));
}

/// Ask the worker for the daemon's version and journal; the draft dialog opens
/// on the answer (`open_feedback`).
pub fn ask_feedback(ui: &Rc<App>) {
    ui.send(Req::Feedback);
}

/// The Send Feedback dialog: the included context (read-only, expandable), the
/// person's words, the journal opt-in showing exactly what it would attach, and
/// the two hand-offs, each behind a confirm.
pub fn open_feedback(ui: &Rc<App>, daemon: Option<String>, journal: Vec<String>) {
    let layout = format!("{}x{}", ui.window.width(), ui.window.height());
    let ctx = Rc::new(app_support::context("djg", daemon, Some(layout)));
    let journal: Rc<Vec<String>> = Rc::new(journal.into_iter().take(feedback::JOURNAL_LINES).collect());

    let col = column();
    let note = gtk::Label::new(Some(gui::DRAFT_NOTE));
    note.add_css_class("dim-label");
    note.set_wrap(true);
    note.set_xalign(0.0);
    col.append(&note);

    let included = adw::ExpanderRow::builder().title(gui::CONTEXT_LABEL).build();
    let ctx_label = gtk::Label::new(Some(&ctx.line()));
    ctx_label.set_selectable(true);
    ctx_label.set_wrap(true);
    ctx_label.set_xalign(0.0);
    ctx_label.set_margin_start(12);
    ctx_label.set_margin_end(12);
    ctx_label.set_margin_top(8);
    ctx_label.set_margin_bottom(8);
    included.add_row(&ctx_label);
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    list.append(&included);
    col.append(&list);

    let prompt = gtk::Label::new(Some(copy::DRAFT_PROMPT));
    prompt.add_css_class("heading");
    prompt.set_xalign(0.0);
    col.append(&prompt);
    let text = gtk::TextView::builder()
        .wrap_mode(gtk::WrapMode::WordChar)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(10)
        .right_margin(10)
        .height_request(150)
        .build();
    text.update_property(&[gtk::accessible::Property::Label(copy::DRAFT_PROMPT)]);
    let frame = gtk::Frame::new(None);
    frame.set_child(Some(&text));
    col.append(&frame);

    let attach = gtk::CheckButton::with_label(gui::JOURNAL_BOX);
    col.append(&attach);
    let shown = gtk::Label::new(Some(&if journal.is_empty() {
        gui::JOURNAL_NONE.to_string()
    } else {
        journal.iter().map(|l| format!("- {l}")).collect::<Vec<_>>().join("\n")
    }));
    shown.add_css_class("dim-label");
    shown.set_selectable(true);
    shown.set_wrap(true);
    shown.set_xalign(0.0);
    let shown_rev = gtk::Revealer::builder().child(&shown).build();
    col.append(&shown_rev);
    attach.connect_toggled({
        let r = shown_rev.clone();
        move |c| r.set_reveal_child(c.is_active())
    });

    let mail = gtk::Button::with_label(gui::SEND_MAIL);
    mail.add_css_class("pill");
    mail.add_css_class("suggested-action");
    let issue = gtk::Button::with_label(gui::SEND_ISSUE);
    issue.add_css_class("pill");
    let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    buttons.set_halign(gtk::Align::Center);
    buttons.append(&mail);
    buttons.append(&issue);
    col.append(&buttons);
    let sync = {
        let (mail, issue) = (mail.clone(), issue.clone());
        move |b: &gtk::TextBuffer| {
            let has = !b.text(&b.start_iter(), &b.end_iter(), false).trim().is_empty();
            mail.set_sensitive(has);
            issue.set_sensitive(has);
        }
    };
    sync(&text.buffer());
    text.buffer().connect_changed(sync);

    let d = dialog(gui::MENU_FEEDBACK, &col, 560);
    for (button, is_mail) in [(&mail, true), (&issue, false)] {
        let (ui, d, ctx, journal, text, attach) =
            (ui.clone(), d.clone(), ctx.clone(), journal.clone(), text.clone(), attach.clone());
        button.connect_clicked(move |_| {
            let b = text.buffer();
            let body = b.text(&b.start_iter(), &b.end_iter(), false);
            let Some(draft) = app_support::draft_text(&ctx, &body, attach.is_active(), &journal) else {
                return;
            };
            let url = if is_mail { feedback::mailto_url(&draft) } else { feedback::issue_url(&draft) };
            let cut = feedback::is_cut(&url, &draft).then_some(draft);
            confirm_handoff(&ui, &d, is_mail, url, cut);
        });
    }
    // Headless proof only: prefill the draft and tick the box.
    if std::env::var("DJG_SCREENSHOT").is_ok() {
        if let Ok(body) = std::env::var("DJG_FEEDBACK_BODY") {
            text.buffer().set_text(&body);
        }
        if std::env::var("DJG_FEEDBACK_JOURNAL").is_ok() {
            attach.set_active(true);
        }
        included.set_expanded(true);
    }
    d.present(Some(&ui.window));
    // Headless proof only: press a send button (the confirm opens; nothing is
    // handed over until Open).
    if std::env::var("DJG_SCREENSHOT").is_ok() {
        match std::env::var("DJG_FEEDBACK_SEND").as_deref() {
            Ok("mail") => mail.emit_clicked(),
            Ok("issue") => issue.emit_clicked(),
            _ => {}
        }
    }
}

/// The explicit confirm, then the hand-off. On no handler, the URL itself. `cut`
/// is the full text when the link had to cut it: only then is "Copy Full Text"
/// offered, and the clipboard is written only on that click.
fn confirm_handoff(ui: &Rc<App>, draft: &adw::Dialog, is_mail: bool, url: String, cut: Option<String>) {
    let body = match &cut {
        Some(_) => format!("{}\n\n{}", gui::CONFIRM_BODY, gui::CUT_NOTE),
        None => gui::CONFIRM_BODY.to_string(),
    };
    let a = adw::AlertDialog::new(Some(if is_mail { gui::CONFIRM_MAIL } else { gui::CONFIRM_ISSUE }), Some(&body));
    a.add_responses(&[("cancel", gui::CANCEL)]);
    if let Some(full) = cut {
        a.add_response("copy", gui::COPY_FULL);
        let ui = ui.clone();
        a.connect_response(Some("copy"), move |_, _| {
            ui.window.clipboard().set_text(&full);
            ui.say(copy::COPIED);
        });
    }
    a.add_responses(&[("open", gui::OPEN)]);
    a.set_response_appearance("open", adw::ResponseAppearance::Suggested);
    a.set_default_response(Some("open"));
    a.set_close_response("cancel");
    let (ui2, draft) = (ui.clone(), draft.clone());
    a.connect_response(Some("open"), move |_, _| {
        if app_support::open_uri(&url) {
            draft.close();
            ui2.say(gui::HANDED);
        } else {
            let f = adw::AlertDialog::new(Some(gui::NO_HANDLER), None);
            let l = gtk::Label::new(Some(&url));
            l.set_selectable(true);
            l.set_wrap(true);
            l.set_wrap_mode(gtk::pango::WrapMode::Char);
            l.set_max_width_chars(48);
            f.set_extra_child(Some(&l));
            f.add_response("close", gui::CLOSE);
            f.present(Some(&ui2.window));
        }
    });
    a.present(Some(&ui.window));
}
