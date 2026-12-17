//! What leaves this machine, in libadwaita. Every word is `hypodj_setup::egress`'s
//! and every decision is `hypodj_app::egress::Page`'s (the same one djq uses), so
//! this file is only the widgets: a boxed list with one switch per third-party
//! path, and an alert carrying the core's echo before anything is turned on.

use std::cell::RefCell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;

use hypodj_app::egress::{daemon_view, Page};
use hypodj_client::config::{self, Env};
use hypodj_setup::egress;

use crate::support::{column, dialog};
use crate::ui::App;

/// The menu action `app.egress`.
pub fn install(ui: &Rc<App>, app: &adw::Application) {
    let entry = gio::ActionEntry::builder("egress")
        .activate({
            let ui = ui.clone();
            move |_: &adw::Application, _, _| show(&ui)
        })
        .build();
    app.add_action_entries([entry]);
}

fn open_page() -> Page {
    let env = Env { get: &|k| std::env::var(k).ok() };
    let (host, port) = config::resolve(None, None, &env);
    Page::open(egress::Gatekeeper::from_env(), egress::BY_DJG, daemon_view(host, port))
}

/// Open the page.
pub fn show(ui: &Rc<App>) {
    present(ui, Rc::new(RefCell::new(open_page())));
}

fn label(text: &str, css: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_wrap(true);
    l.set_xalign(0.0);
    for c in css {
        l.add_css_class(c);
    }
    l
}

/// Build the dialog from the page's current state. Every click rebuilds it, so a
/// switch always shows what the file now says.
fn present(ui: &Rc<App>, page: Rc<RefCell<Page>>) {
    let col = column();
    let (said, lines, rows) = {
        let p = page.borrow();
        (p.said.clone(), p.lines(), p.rows())
    };
    if !said.is_empty() {
        col.append(&label(&said.join("\n"), &["heading"]));
    }
    // The headline (and an unreadable-file line, when there is one): every status
    // line above the per-row lines, which the list below shows as rows.
    let head = page.borrow().head_lines();
    col.append(&label(&head.join("\n"), &[]));
    let list = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    list.add_css_class("boxed-list");
    let d = dialog(egress::TITLE, &col, 560);
    for r in &rows {
        let sub = std::iter::once(r.line.as_str()).chain(r.terms.as_deref()).collect::<Vec<_>>().join("\n");
        let row = adw::ActionRow::builder().title(&r.id).subtitle(gtk::glib::markup_escape_text(&sub).as_str()).build();
        if r.switchable {
            let sw = gtk::Switch::builder().active(r.on).valign(gtk::Align::Center).build();
            sw.update_property(&[gtk::accessible::Property::Label(&r.name)]);
            let (ui, page, d, id) = (ui.clone(), page.clone(), d.clone(), r.id.clone());
            sw.connect_state_set(move |_, on| {
                page.borrow_mut().toggle(&id, on);
                d.close();
                if page.borrow().pending.is_some() {
                    confirm(&ui, page.clone());
                } else {
                    present(&ui, page.clone());
                }
                gtk::glib::Propagation::Stop
            });
            row.add_suffix(&sw);
            row.set_activatable_widget(Some(&sw));
        }
        list.append(&row);
    }
    col.append(&list);
    if let Some(hint) = lines.last() {
        col.append(&label(hint, &["dim-label", "caption"]));
    }
    d.present(Some(&ui.window));
}

/// The echo before an enable, with the core's two choices.
fn confirm(ui: &Rc<App>, page: Rc<RefCell<Page>>) {
    let Some(pending) = page.borrow().pending.clone() else { return };
    let mut lines = pending.lines.into_iter();
    let heading = lines.next().unwrap_or_default();
    let body = lines.collect::<Vec<_>>().join("\n");
    let a = adw::AlertDialog::new(Some(&heading), Some(&body));
    a.add_responses(&[("off", egress::CHOICE_OFF), ("on", egress::CHOICE_ON)]);
    a.set_response_appearance("on", adw::ResponseAppearance::Suggested);
    a.set_default_response(Some("off"));
    a.set_close_response("off");
    let ui2 = ui.clone();
    a.connect_response(None, move |_, resp| {
        if resp == "on" {
            page.borrow_mut().confirm();
        } else {
            page.borrow_mut().cancel();
        }
        present(&ui2, page.clone());
    });
    a.present(Some(&ui.window));
}
