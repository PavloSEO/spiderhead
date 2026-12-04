//! Логи × скан: the opened log joined to a finished scan, one tab per view.

use eframe::egui::{self, vec2, RichText};
use serde_json::{json, Value};

use crate::i18n;
use crate::theme::{space, ty, Palette};
use crate::ui::kit;
use crate::ui::kit::icons as ph;
use crate::ui::DesktopApp;

/// The Логи × скан screen.
pub fn show(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette) {
    if app.model.logs.report.is_none() {
        kit::empty_state(
            ui,
            p,
            ph::DESCRIPTION,
            i18n::LOGS_JOIN_TITLE,
            i18n::LOGS_JOIN_NEED_LOG,
            None,
        );
        return;
    }
    if app.model.logs.join_scan.is_empty() {
        if let Some(scan) = &app.model.scan {
            app.model.logs.join_scan = scan.path.to_string_lossy().into_owned();
        }
    }
    egui::ScrollArea::vertical()
        .id_salt("logs-join")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            ui.add_space(space::MD);
            ui.label(kit::bold(i18n::LOGS_JOIN_TITLE).size(ty::TITLE));
            ui.add_space(space::XS);
            ui.label(RichText::new(i18n::LOGS_JOIN_HINT).color(p.weak));
            ui.add_space(space::MD);
            scan_field(ui, app, p);
            ui.add_space(space::MD);
            if app.model.logs.join_pending.is_some() {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label(RichText::new(i18n::LOGS_JOIN_RUNNING).color(p.weak));
                });
                return;
            }
            if let Some(answer) = app.model.logs.join.clone() {
                result(ui, app, p, &answer);
            }
            ui.add_space(space::XL);
        });
}

fn scan_field(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(i18n::LOGS_JOIN_SCAN).color(p.weak));
        let edit = egui::TextEdit::singleline(&mut app.model.logs.join_scan)
            .desired_width((ui.available_width() - 180.0).max(240.0))
            .margin(vec2(10.0, 8.0))
            .hint_text("…/scan.sqlite");
        let response = ui.add(edit);
        let run = ui.add_enabled(
            app.model.logs.join_pending.is_none(),
            egui::Button::new(kit::bold(i18n::LOGS_JOIN_RUN).color(p.on_accent)).fill(p.accent),
        );
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let scan = app.model.logs.join_scan.trim().to_string();
        if run.clicked() || enter {
            app.act("logs.join", json!({"scan": scan}));
        }
    });
}

fn result(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette, answer: &Value) {
    if answer["ok"] != json!(true) {
        let error = answer["error"].as_str().unwrap_or("join failed");
        ui.label(RichText::new(error).color(p.critical));
        return;
    }
    // Tabs: each view with its total, or a dash when the core refused it.
    ui.horizontal_wrapped(|ui| {
        for (view, label) in i18n::LOGS_JOIN_VIEWS {
            let v = &answer["views"][view];
            let count = v["total"]
                .as_i64()
                .map(kit::thousands)
                .unwrap_or_else(|| "—".into());
            let selected = app.model.logs.join_view == view;
            if ui
                .selectable_label(selected, format!("{label} · {count}"))
                .clicked()
            {
                app.act("logs.join_view", json!({"view": view}));
            }
        }
    });
    ui.add_space(space::SM);
    let view = app.model.logs.join_view.clone();
    let v = &answer["views"][view.as_str()];
    if v["ok"] != json!(true) {
        let reason = v["reason"].as_str().or(v["error"].as_str()).unwrap_or("");
        ui.label(RichText::new(reason).color(p.warning));
        return;
    }
    let rows = v["rows"].as_array().cloned().unwrap_or_default();
    let cols: Vec<(&str, &str)> = i18n::LOGS_JOIN_COLS
        .iter()
        .copied()
        .filter(|(k, _)| rows.first().is_some_and(|r| r.get(*k).is_some()))
        .collect();
    kit::card(ui, p, |ui| {
        let others = cols.len().saturating_sub(1) as f32;
        let url_w = (ui.available_width() - others * (120.0 + space::LG)).clamp(240.0, 900.0);
        egui::Grid::new(("join-grid", view.as_str()))
            .striped(true)
            .spacing(vec2(space::LG, space::SM))
            .show(ui, |ui| {
                for (_, header) in &cols {
                    ui.label(RichText::new(*header).color(p.weak));
                }
                ui.end_row();
                for row in &rows {
                    for (key, _) in &cols {
                        let text = cell_text(key, &row[*key]);
                        if *key == "url" {
                            let full = row[*key].as_str().unwrap_or("");
                            ui.allocate_ui_with_layout(
                                vec2(url_w, 22.0),
                                egui::Layout::left_to_right(egui::Align::Center),
                                |ui| {
                                    ui.set_width(url_w);
                                    ui.add(
                                        egui::Label::new(RichText::new(path_of(full))).truncate(),
                                    )
                                    .on_hover_text(full);
                                },
                            );
                        } else {
                            ui.label(text);
                        }
                    }
                    ui.end_row();
                }
            });
        ui.add_space(space::XS);
        ui.label(
            RichText::new(i18n::logs_join_shown(
                rows.len(),
                v["total"].as_i64().unwrap_or(0),
            ))
            .color(p.faint)
            .size(ty::CAPTION),
        );
    });
    ui.add_space(space::XS);
    ui.label(
        RichText::new(i18n::LOGS_JOIN_NOTE)
            .color(p.faint)
            .size(ty::CAPTION),
    );
}

/// `/path?query` of an absolute URL; anything else as is.
fn path_of(url: &str) -> &str {
    url.split_once("://")
        .and_then(|(_, rest)| rest.find('/').map(|i| &rest[i..]))
        .unwrap_or(url)
}

/// One cell: numbers grouped, indexability as yes/no, dates to the minute.
fn cell_text(key: &str, value: &Value) -> String {
    match value {
        Value::Null => "—".into(),
        Value::Number(n) if key == "status_directives_indexable" => if n.as_i64() == Some(1) {
            "да"
        } else {
            "нет"
        }
        .into(),
        Value::Number(n) if key == "status" => n.to_string(),
        Value::Number(n) => n
            .as_i64()
            .map(kit::thousands)
            .unwrap_or_else(|| n.to_string()),
        Value::String(s) if key == "last_visit" => s.get(..16).unwrap_or(s).replace('T', " "),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_read_like_the_screen() {
        assert_eq!(path_of("https://a.test/x/y?q=1"), "/x/y?q=1");
        assert_eq!(path_of("https://a.test"), "https://a.test");
        assert_eq!(path_of("/old/"), "/old/");
        assert_eq!(cell_text("status_directives_indexable", &json!(0)), "нет");
        assert_eq!(cell_text("visits", &json!(12345)), kit::thousands(12345));
        assert_eq!(
            cell_text("last_visit", &json!("2026-12-07T13:10:00+00:00")),
            "2026-12-07 13:10"
        );
        assert_eq!(cell_text("status", &Value::Null), "—");
    }
}
