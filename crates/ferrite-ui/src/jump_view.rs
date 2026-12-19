//! Frecency jump (`z` / Ctrl+P): type part of a folder name; folders you
//! visit often and recently come first, each with a usage bar and its visit
//! count.

use std::path::{Path, PathBuf};

use egui::{Align2, Context, Id, Rect, ScrollArea, Sense, Ui, pos2, vec2};
use ferrite_core::frecency::{Frecency, Ranked};

use crate::explorer::scroll_into_view;
use crate::finder::{self, Nav};
use crate::{popup, theme};

const ROW_HEIGHT: f32 = 46.0;
const VISIBLE_ROWS: f32 = 9.0;
const LIMIT: usize = 100;

pub enum Outcome {
    Open,
    Close,
    Jump(PathBuf),
}

#[derive(Default)]
pub struct JumpView {
    pub query: String,
    selected: usize,
    opened_at: Option<f64>,
    scroll_to_selected: bool,
    scroll_offset: f32,
}

impl JumpView {
    pub fn ui(
        &mut self,
        ctx: &Context,
        screen: Rect,
        frecency: &Frecency,
        now: i64,
        home: Option<&Path>,
    ) -> Outcome {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let results = frecency.rank(&self.query, now, LIMIT);
        self.selected = self.selected.min(results.len().saturating_sub(1));
        let nav = Nav::read(ctx);
        if nav.close {
            return Outcome::Close;
        }
        if nav.accept {
            return match results.get(self.selected) {
                Some(r) => Outcome::Jump(PathBuf::from(&r.path)),
                None => Outcome::Close,
            };
        }
        if nav.delta != 0 && !results.is_empty() {
            self.selected = nav.moved(self.selected, results.len());
            self.scroll_to_selected = true;
        }

        let width = theme::PALETTE_WIDTH.min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.16);
        let id = Id::new("ferrite_jump");
        let mut clicked = None;
        popup::show(ctx, id, top, width, opened_at, |ui| {
            if finder::query_box(
                ui,
                id.with("query"),
                &mut self.query,
                "Jump to a folder you've visited…",
            ) {
                self.selected = 0;
            }
            finder::divider(ui);
            clicked = self.list(ui, &results, home);
        });
        match clicked {
            Some(path) => Outcome::Jump(path),
            None => Outcome::Open,
        }
    }

    fn list(&mut self, ui: &mut Ui, results: &[Ranked], home: Option<&Path>) -> Option<PathBuf> {
        if results.is_empty() {
            let text = if self.query.is_empty() {
                "No visits yet: folders you open show up here"
            } else {
                "No matches"
            };
            ui.add_space(6.0);
            ui.label(egui::RichText::new(format!("  {text}")).color(theme::text_dim()));
            ui.add_space(10.0);
            return None;
        }
        let best = results.iter().map(|r| r.score).fold(f64::EPSILON, f64::max);
        let mut clicked = None;
        let mut area = ScrollArea::vertical()
            .max_height(ROW_HEIGHT * VISIBLE_ROWS)
            // Sized from this frame's rows, not last frame's content.
            .min_scrolled_height(ROW_HEIGHT * (results.len() as f32).min(VISIBLE_ROWS))
            .auto_shrink([false, true]);
        if std::mem::take(&mut self.scroll_to_selected)
            && let Some(offset) = scroll_into_view(
                self.selected,
                ROW_HEIGHT,
                self.scroll_offset,
                ROW_HEIGHT * VISIBLE_ROWS,
            )
        {
            area = area.vertical_scroll_offset(offset);
        }
        let output = area.show_rows(ui, ROW_HEIGHT, results.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for i in range {
                let r = &results[i];
                let (rect, response) =
                    ui.allocate_exact_size(vec2(ui.available_width(), ROW_HEIGHT), Sense::click());
                let share = (r.score / best) as f32;
                paint_row(
                    ui,
                    rect,
                    r,
                    share,
                    i == self.selected,
                    response.hovered(),
                    home,
                );
                if response.clicked() {
                    clicked = Some(PathBuf::from(&r.path));
                }
            }
        });
        self.scroll_offset = output.state.offset.y;
        clicked
    }
}

fn paint_row(
    ui: &Ui,
    rect: Rect,
    r: &Ranked,
    share: f32,
    selected: bool,
    hovered: bool,
    home: Option<&Path>,
) {
    let painter = ui.painter();
    let pill = rect.shrink2(vec2(4.0, 2.0));
    if selected {
        painter.rect_filled(pill, theme::CHIP_RADIUS, theme::selection());
    } else if hovered {
        painter.rect_filled(pill, theme::CHIP_RADIUS, theme::hover_fill());
    }
    // Usage bar behind the row: share of the best score.
    let bar = Rect::from_min_size(
        pill.min,
        vec2(pill.width() * share.clamp(0.02, 1.0), pill.height()),
    );
    painter.rect_filled(
        bar,
        theme::CHIP_RADIUS,
        theme::with_opacity(theme::ember(), theme::SIZE_BAR_OPACITY),
    );

    finder::icon(painter, rect.left() + 16.0, rect.center().y, true);
    let text_left = rect.left() + 16.0 + theme::ROW_ICON_SIZE + 12.0;
    let visits = if r.visits == 1 {
        "1 visit".to_owned()
    } else {
        format!("{} visits", r.visits)
    };
    // The folder name, highlighted, over its parent path.
    let path = std::path::Path::new(&r.path);
    let name = path
        .file_name()
        .map_or_else(|| r.path.clone(), |n| n.to_string_lossy().into_owned());
    let offset = (r.path.chars().count() - name.chars().count()) as u32;
    let matched: Vec<u32> = r
        .matched
        .iter()
        .filter_map(|&i| i.checked_sub(offset))
        .collect();
    let parent = path
        .parent()
        .map(|p| finder::tilde(&p.to_string_lossy(), home))
        .unwrap_or_default();
    let max_w = rect.right() - text_left - 100.0;
    let name = painter.layout_job(finder::highlighted(
        &name,
        &matched,
        theme::ui_font(theme::ROW_FONT_SIZE),
        max_w,
        selected,
    ));
    painter.galley(pos2(text_left, rect.top() + 5.0), name, theme::text());
    let parent = painter.layout_job(finder::dim_line(
        &parent,
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.5),
        max_w,
    ));
    painter.galley(
        pos2(text_left, rect.bottom() - 19.0),
        parent,
        theme::text_dim(),
    );
    painter.text(
        pos2(rect.right() - 14.0, rect.center().y),
        Align2::RIGHT_CENTER,
        visits,
        theme::mono_font(theme::STATUS_FONT_SIZE - 1.0),
        theme::text_dim(),
    );
}
