//! Анализ логов mode: one access log analysed on this machine
//! (`spiderhead_log_analyzer::analyze`) — who crawls the site, what they get
//! back, which URLs they spend the budget on, day by day.

use crate::ui::kit::icons as ph;
use eframe::egui::{self, vec2, RichText};
use serde_json::{json, Value};

use crate::app::Nav;
use crate::i18n;
use crate::theme::{space, ty, Palette};
use crate::ui::kit;
use crate::ui::DesktopApp;

mod join;

/// The logs section shown for `nav`.
pub fn show(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette) {
    if app.model.nav == Nav::LogsCompare {
        join::show(ui, app, p);
        return;
    }
    match app.model.logs.report.clone() {
        None => open_page(ui, app, p),
        Some(report) => {
            egui::ScrollArea::vertical()
                .id_salt("logs-page")
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    ui.add_space(space::MD);
                    report_page(ui, app, p, &report);
                    ui.add_space(space::XL);
                });
        }
    }
}

/// No log yet: a path field and the open button.
fn open_page(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette) {
    ui.vertical_centered(|ui| {
        ui.add_space(space::XL * 2.5);
        let (rect, _) = ui.allocate_exact_size(vec2(64.0, 64.0), egui::Sense::hover());
        ui.painter()
            .circle_filled(rect.center(), 32.0, Palette::tint(p.accent, 30));
        ui.painter().text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            ph::DESCRIPTION,
            egui::FontId::new(30.0, egui::FontFamily::Proportional),
            p.accent,
        );
        ui.add_space(space::MD);
        ui.label(kit::bold(i18n::LOGS_EMPTY_TITLE).size(ty::TITLE));
        ui.add_space(space::XS);
        ui.label(RichText::new(i18n::LOGS_OPEN_HINT).color(p.weak));
        ui.add_space(space::XL);
        if let Some((path, _, _)) = &app.model.logs.pending {
            let name = std::path::Path::new(path)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone());
            ui.spinner();
            ui.add_space(space::SM);
            ui.label(RichText::new(i18n::logs_reading(&name)).color(p.weak))
                .on_hover_text(path.as_str());
            return;
        }
        kit::card(ui, p, |ui| {
            ui.set_width(620.0);
            ui.label(RichText::new(i18n::LOGS_OPEN_LABEL).color(p.weak));
            open_field(ui, app, p);
        });
        if !app.model.status.is_empty() {
            ui.add_space(space::SM);
            ui.label(RichText::new(&app.model.status).color(p.critical));
        }
    });
}

fn open_field(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette) {
    ui.horizontal(|ui| {
        let edit = egui::TextEdit::singleline(&mut app.model.logs.draft)
            .desired_width(ui.available_width() - 140.0)
            .margin(vec2(10.0, 8.0))
            .hint_text("…/access.log");
        let response = ui.add(edit);
        let open = ui.add(
            egui::Button::new(
                kit::bold(format!("{}  {}", ph::FOLDER_OPEN, i18n::LOGS_OPEN)).color(p.on_accent),
            )
            .fill(p.accent),
        );
        let enter = response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let path = app.model.logs.draft.trim().to_string();
        if (open.clicked() || enter) && !path.is_empty() {
            app.act("logs.open", json!({"path": path}));
        }
    });
}

/// The day window: two date fields, apply, reset; what the window left out.
fn period_bar(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette, report: &Value) {
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(i18n::LOGS_PERIOD).color(p.weak));
        let field = |ui: &mut egui::Ui, text: &mut String, hint: &str| {
            ui.add(
                egui::TextEdit::singleline(text)
                    .desired_width(110.0)
                    .hint_text(hint),
            )
        };
        let from_hint = day(report, "from");
        let to_hint = day(report, "to");
        ui.label(RichText::new(i18n::LOGS_PERIOD_FROM).color(p.weak));
        let a = field(ui, &mut app.model.logs.draft_from, &from_hint);
        ui.label(RichText::new(i18n::LOGS_PERIOD_TO).color(p.weak));
        let b = field(ui, &mut app.model.logs.draft_to, &to_hint);
        let enter =
            (a.lost_focus() || b.lost_focus()) && ui.input(|i| i.key_pressed(egui::Key::Enter));
        if ui.button(i18n::LOGS_PERIOD_APPLY).clicked() || enter {
            let (from, to) = (
                app.model.logs.draft_from.clone(),
                app.model.logs.draft_to.clone(),
            );
            app.act("logs.dates", json!({"from": from, "to": to}));
        }
        let filtered = !app.model.logs.date_from.is_empty() || !app.model.logs.date_to.is_empty();
        if filtered && ui.button(i18n::LOGS_PERIOD_ALL).clicked() {
            app.act("logs.dates", json!({"from": "", "to": ""}));
        }
        if let Some(n) = report
            .pointer("/date_filter/excluded")
            .and_then(Value::as_i64)
        {
            ui.label(RichText::new(i18n::logs_excluded(n)).color(p.faint));
        }
        if app.model.logs.busy() {
            ui.spinner();
        }
    });
}

/// `YYYY-MM-DD` of the report period's `from`/`to`.
fn day(report: &Value, key: &str) -> String {
    report
        .pointer(&format!("/period/{key}"))
        .and_then(Value::as_str)
        .map(|s| s.get(..10).unwrap_or(s).to_string())
        .unwrap_or_default()
}

/// Under the bots table: the DNS verdicts, or the note and the button that runs the check.
fn dns_block(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette, report: &Value) {
    if app.model.logs.busy() {
        ui.horizontal(|ui| {
            ui.spinner();
            ui.label(RichText::new(i18n::LOGS_DNS_RUNNING).color(p.weak));
        });
        return;
    }
    let v = crate::app::logs_verdicts(report);
    let n = |k: &str| v[k].as_u64().unwrap_or(0);
    if !v["requested"].as_bool().unwrap_or(false) {
        ui.horizontal_wrapped(|ui| {
            ui.label(
                RichText::new(i18n::LOGS_UNVERIFIED)
                    .color(p.faint)
                    .size(ty::CAPTION),
            );
            if ui
                .button(format!("{}  {}", ph::VERIFIED, i18n::LOGS_DNS_RUN))
                .on_hover_text(i18n::LOGS_DNS_HINT)
                .clicked()
            {
                app.act("logs.verify", json!({}));
            }
        });
        return;
    }
    if v["dns_available"] == json!(false) {
        ui.label(RichText::new(i18n::LOGS_DNS_UNAVAILABLE).color(p.warning));
        return;
    }
    ui.label(
        RichText::new(i18n::logs_dns_summary(
            n("verified"),
            n("fake"),
            n("unchecked"),
        ))
        .color(if n("fake") > 0 { p.critical } else { p.weak }),
    );
    for row in v["fake_ips"].as_array().into_iter().flatten().take(20) {
        ui.label(
            RichText::new(format!(
                "{}  {} · {} · {}",
                ph::WARNING,
                row["ip"].as_str().unwrap_or(""),
                row["bot"].as_str().unwrap_or(""),
                i18n::logs_visits(row["visits"].as_i64().unwrap_or(0)),
            ))
            .color(p.critical)
            .size(ty::CAPTION),
        );
    }
}

/// One bot row of the table, joined with its family's answer codes.
struct BotRow {
    name: String,
    family: String,
    hits: i64,
    ips: i64,
    bytes: i64,
    by_class: [i64; 4],
}

/// A right-aligned numeric cell of fixed width, so a column never stretches
/// across the card.
fn cell(ui: &mut egui::Ui, text: RichText) {
    ui.allocate_ui_with_layout(
        vec2(90.0, 22.0),
        egui::Layout::right_to_left(egui::Align::Center),
        |ui| ui.label(text),
    );
}

fn int(v: Option<&Value>) -> i64 {
    v.and_then(Value::as_i64).unwrap_or(0)
}

/// Answer counts of one family by class: 2xx, 3xx, 4xx, 5xx.
fn classes(report: &Value, family: &str) -> [i64; 4] {
    let mut out = [0; 4];
    if let Some(codes) = report
        .get("status_by_family")
        .and_then(|f| f.get(family))
        .and_then(Value::as_object)
    {
        for (code, n) in codes {
            let class = code
                .chars()
                .next()
                .and_then(|c| c.to_digit(10))
                .unwrap_or(0);
            if (2..=5).contains(&class) {
                out[class as usize - 2] += n.as_i64().unwrap_or(0);
            }
        }
    }
    out
}

/// The family a bot name belongs to (`by_family` maps family → {name: hits}).
fn family_of(report: &Value, name: &str) -> String {
    report
        .get("by_family")
        .and_then(Value::as_object)
        .and_then(|families| {
            families
                .iter()
                .find(|(_, names)| names.get(name).is_some())
                .map(|(family, _)| family.clone())
        })
        .unwrap_or_else(|| name.to_lowercase())
}

fn bot_rows(report: &Value) -> Vec<BotRow> {
    let mut rows: Vec<BotRow> = report
        .get("bots")
        .and_then(Value::as_array)
        .map(|bots| {
            bots.iter()
                .map(|b| {
                    let name = b
                        .get("name")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string();
                    let family = family_of(report, &name);
                    BotRow {
                        by_class: classes(report, &family),
                        family,
                        hits: int(b.get("hits")),
                        ips: int(b.get("unique_ips")),
                        bytes: int(b.get("bytes")),
                        name,
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    rows.sort_by_key(|b| std::cmp::Reverse(b.hits));
    rows
}

fn report_page(ui: &mut egui::Ui, app: &mut DesktopApp, p: &Palette, report: &Value) {
    let lines = report.get("lines");
    let total = int(lines.and_then(|l| l.get("parsed")));
    let skipped = int(lines.and_then(|l| l.get("skipped")));
    let bots = bot_rows(report);
    let bot_hits: i64 = bots.iter().map(|b| b.hits).sum();
    let human = int(report
        .get("by_family")
        .and_then(|f| f.get("human"))
        .and_then(|h| h.get("human")));
    let bot_errors: i64 = bots.iter().map(|b| b.by_class[2] + b.by_class[3]).sum();

    // Header: which file, which format, which period.
    ui.horizontal(|ui| {
        let path = &app.model.logs.path;
        let name = std::path::Path::new(path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.clone());
        ui.label(kit::bold(name).size(ty::TITLE))
            .on_hover_text(path.as_str());
        let format = report.get("format").and_then(Value::as_str).unwrap_or("");
        let period = report.get("period");
        let day = |k: &str| {
            period
                .and_then(|v| v.get(k))
                .and_then(Value::as_str)
                .map(|s| s.get(..10).unwrap_or(s).to_string())
                .unwrap_or_default()
        };
        ui.label(
            RichText::new(format!("{format} · {} — {}", day("from"), day("to"))).color(p.weak),
        );
        if skipped > 0 {
            ui.label(RichText::new(i18n::logs_skipped(skipped)).color(p.warning));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button(i18n::LOGS_OTHER).clicked() {
                app.act("logs.close", json!({}));
            }
        });
    });
    ui.add_space(space::MD);

    period_bar(ui, app, p, report);
    ui.add_space(space::MD);

    // KPI row.
    let share = |n: i64| {
        if total > 0 {
            format!(" · {}%", (n as f64 * 100.0 / total as f64).round())
        } else {
            String::new()
        }
    };
    ui.horizontal(|ui| {
        let w = ((ui.available_width() - 3.0 * space::MD) / 4.0).max(160.0);
        kit::kpi_card(
            ui,
            p,
            w,
            ph::DESCRIPTION,
            i18n::LOGS_KPI_REQUESTS,
            &kit::thousands(total),
            p.accent,
            false,
        );
        kit::kpi_card(
            ui,
            p,
            w,
            ph::SMART_TOY,
            i18n::LOGS_KPI_BOTS,
            &format!("{}{}", kit::thousands(bot_hits), share(bot_hits)),
            p.accent,
            false,
        );
        kit::kpi_card(
            ui,
            p,
            w,
            ph::PERSON,
            i18n::LOGS_KPI_PEOPLE,
            &format!("{}{}", kit::thousands(human), share(human)),
            p.status_codes[0],
            false,
        );
        let tone = if bot_errors > 0 {
            p.critical
        } else {
            p.status_codes[0]
        };
        kit::kpi_card(
            ui,
            p,
            w,
            ph::WARNING,
            i18n::LOGS_KPI_BOT_ERRORS,
            &format!("{}{}", kit::thousands(bot_errors), share(bot_errors)),
            tone,
            false,
        );
    });
    ui.add_space(space::LG);

    // Bots table.
    kit::caption(ui, p, i18n::LOGS_BOTS);
    ui.add_space(space::XS);
    kit::card(ui, p, |ui| {
        // A narrow window scrolls the table sideways instead of letting it
        // run past the card.
        egui::ScrollArea::horizontal()
            .id_salt("logs-bots-scroll")
            .show(ui, |ui| {
                egui::Grid::new("logs-bots")
                    .num_columns(8)
                    .striped(true)
                    .min_col_width(70.0)
                    .spacing(vec2(space::LG, 6.0))
                    .show(ui, |ui| {
                        for (i, h) in i18n::LOGS_COLS.iter().enumerate() {
                            let t = RichText::new(*h).color(p.weak).size(ty::CAPTION);
                            if i == 0 {
                                ui.label(t);
                            } else {
                                cell(ui, t);
                            }
                        }
                        ui.end_row();
                        let num = |ui: &mut egui::Ui, text: String, color: egui::Color32| {
                            cell(ui, RichText::new(text).color(color));
                        };
                        for b in &bots {
                            if ui
                                .selectable_label(
                                    app.model.logs.family == b.family,
                                    kit::bold(&b.name),
                                )
                                .clicked()
                            {
                                app.act("logs.family", json!({"family": b.family}));
                            }
                            num(ui, kit::thousands(b.hits), p.text);
                            num(
                                ui,
                                share(b.hits).trim_start_matches(" · ").to_string(),
                                p.weak,
                            );
                            num(ui, kit::thousands(b.ips), p.text);
                            num(ui, kit::thousands(b.by_class[1]), p.text);
                            let warn = |n: i64| if n > 0 { p.critical } else { p.weak };
                            num(ui, kit::thousands(b.by_class[2]), warn(b.by_class[2]));
                            num(ui, kit::thousands(b.by_class[3]), warn(b.by_class[3]));
                            num(ui, kit::human_bytes(b.bytes), p.weak);
                            ui.end_row();
                        }
                    });
            });
        ui.add_space(space::XS);
        dns_block(ui, app, p, report);
    });
    ui.add_space(space::LG);

    // Daily requests and top URLs side by side.
    ui.columns(2, |cols| {
        kit::caption(&mut cols[0], p, i18n::LOGS_DAILY);
        cols[0].add_space(space::XS);
        kit::card(&mut cols[0], p, |ui| {
            let daily: Vec<(String, f64)> = report
                .get("daily")
                .and_then(Value::as_object)
                .map(|d| {
                    d.iter()
                        .map(|(k, v)| {
                            (
                                k.get(5..).unwrap_or(k).to_string(),
                                v.as_f64().unwrap_or(0.0),
                            )
                        })
                        .collect()
                })
                .unwrap_or_default();
            let labels: Vec<&str> = daily.iter().map(|(k, _)| k.as_str()).collect();
            let values: Vec<f64> = daily.iter().map(|(_, v)| *v).collect();
            let size = vec2(ui.available_width(), 220.0);
            kit::chart::bar_chart(
                ui,
                p,
                &labels,
                &kit::chart::Series {
                    name: i18n::LOGS_KPI_REQUESTS,
                    color: p.accent,
                    values: &values,
                },
                size,
            );
        });

        let family = if app.model.logs.family.is_empty() {
            bots.first().map(|b| b.family.clone()).unwrap_or_default()
        } else {
            app.model.logs.family.clone()
        };
        let shown = bots
            .iter()
            .find(|b| b.family == family)
            .map(|b| b.name.clone())
            .unwrap_or_else(|| family.clone());
        kit::caption(&mut cols[1], p, &format!("{} · {shown}", i18n::LOGS_TOP));
        cols[1].add_space(space::XS);
        kit::card(&mut cols[1], p, |ui| {
            ui.set_width(ui.available_width());
            let mut paths: Vec<(String, i64)> = report
                .get("top_paths_by_family")
                .and_then(|t| t.get(&family))
                .and_then(Value::as_object)
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| (k.clone(), v.as_i64().unwrap_or(0)))
                        .collect()
                })
                .unwrap_or_default();
            paths.sort_by_key(|p| std::cmp::Reverse(p.1));
            // Path on the left, count on the right; the path gets every
            // point the count does not need.
            for (path, n) in paths.iter().take(12) {
                ui.horizontal(|ui| {
                    let count = kit::thousands(*n);
                    let room = ui.available_width() - 80.0;
                    ui.allocate_ui_with_layout(
                        vec2(room, 22.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            ui.add(egui::Label::new(path.as_str()).truncate())
                                .on_hover_text(path.as_str());
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(count)
                    });
                });
            }
        });
    });

    // Findings.
    let findings: Vec<&str> = report
        .get("findings")
        .and_then(Value::as_array)
        .map(|f| f.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    if !findings.is_empty() {
        ui.add_space(space::LG);
        kit::caption(ui, p, i18n::LOGS_FINDINGS);
        ui.add_space(space::XS);
        kit::card(ui, p, |ui| {
            ui.set_width(ui.available_width());
            for f in findings {
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(ph::WARNING).color(p.warning));
                    ui.label(f);
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report() -> Value {
        json!({
            "by_family": {"googlebot": {"Googlebot": 10}, "human": {"human": 5}},
            "bots": [{"name": "Googlebot", "hits": 10, "unique_ips": 3, "bytes": 100}],
            "status_by_family": {"googlebot": {"200": 6, "301": 1, "404": 2, "503": 1}},
        })
    }

    #[test]
    fn bot_rows_join_answer_classes_by_family() {
        let rows = bot_rows(&report());
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].family, "googlebot");
        assert_eq!(rows[0].by_class, [6, 1, 2, 1]);
    }

    #[test]
    fn unknown_family_falls_back_to_the_lowercase_name() {
        assert_eq!(family_of(&report(), "Bingbot"), "bingbot");
    }
}
