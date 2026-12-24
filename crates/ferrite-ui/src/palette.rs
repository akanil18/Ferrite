//! Command palette (Ctrl+K): fuzzy search over every action, each row
//! showing its shortcut.

use egui::text::LayoutJob;
use egui::{
    Context, Id, Key, Modifiers, Rect, ScrollArea, Sense, TextEdit, TextFormat, Ui, pos2, vec2,
};
use nucleo::pattern::{CaseMatching, Normalization, Pattern};
use nucleo::{Config, Matcher, Utf32Str};

use crate::keymap::Keymap;
use crate::{popup, theme};

pub use crate::actions::Action;

/// One palette row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item<T> {
    pub value: T,
    pub title: String,
    /// Char indices of `title` that matched the query.
    pub matched: Vec<u32>,
}

/// Fuzzy-filters `(value, title)` pairs. An empty query keeps the input
/// order; otherwise results are best match first.
pub fn filter<T: Clone>(query: &str, items: &[(T, String)], matcher: &mut Matcher) -> Vec<Item<T>> {
    let pattern = Pattern::parse(query, CaseMatching::Ignore, Normalization::Smart);
    let mut buf = Vec::new();
    let mut scored: Vec<(u32, usize, Item<T>)> = items
        .iter()
        .enumerate()
        .filter_map(|(i, (value, title))| {
            let mut matched = Vec::new();
            let score = pattern.indices(Utf32Str::new(title, &mut buf), matcher, &mut matched)?;
            matched.sort_unstable();
            matched.dedup();
            Some((
                score,
                i,
                Item {
                    value: value.clone(),
                    title: title.clone(),
                    matched,
                },
            ))
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
    scored.into_iter().map(|(_, _, item)| item).collect()
}

/// What the palette wants after a frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome<T> {
    Open,
    Close,
    Run(T),
}

/// A fuzzy picker popup; the command palette is `Picker<Action>`.
pub struct Picker<T> {
    pub query: String,
    selected: usize,
    opened_at: Option<f64>,
    matcher: Matcher,
    scroll_to_selected: bool,
    placeholder: &'static str,
    _marker: std::marker::PhantomData<T>,
}

impl<T: Clone> Picker<T> {
    pub fn new(placeholder: &'static str) -> Self {
        Self {
            query: String::new(),
            selected: 0,
            opened_at: None,
            matcher: Matcher::new(Config::DEFAULT),
            scroll_to_selected: false,
            placeholder,
            _marker: std::marker::PhantomData,
        }
    }

    /// The value of the highlighted row, if any matches the query.
    pub fn current(&mut self, items: &[(T, String)]) -> Option<T> {
        let results = filter(&self.query, items, &mut self.matcher);
        let index = self.selected.min(results.len().saturating_sub(1));
        results.get(index).map(|item| item.value.clone())
    }

    /// Highlights the row holding `value`.
    pub fn select(&mut self, items: &[(T, String)], value: &T)
    where
        T: PartialEq,
    {
        let results = filter(&self.query, items, &mut self.matcher);
        if let Some(index) = results.iter().position(|item| &item.value == value) {
            self.selected = index;
            self.scroll_to_selected = true;
        }
    }

    /// Draws the picker over `screen`. `items` are `(value, title)`, and
    /// `detail` gives the right-hand label (e.g. a shortcut) for a value.
    pub fn ui(
        &mut self,
        ctx: &Context,
        screen: Rect,
        items: &[(T, String)],
        detail: impl Fn(&T) -> Option<String>,
    ) -> Outcome<T> {
        let opened_at = *self.opened_at.get_or_insert_with(|| ctx.input(|i| i.time));
        let results = filter(&self.query, items, &mut self.matcher);
        self.selected = self.selected.min(results.len().saturating_sub(1));

        let (esc, enter, down, up) = ctx.input_mut(|i| {
            (
                i.consume_key(Modifiers::NONE, Key::Escape),
                i.consume_key(Modifiers::NONE, Key::Enter),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowDown)
                    + i.count_and_consume_key(Modifiers::NONE, Key::Tab),
                i.count_and_consume_key(Modifiers::NONE, Key::ArrowUp),
            )
        });
        if esc {
            return Outcome::Close;
        }
        if enter {
            return match results.get(self.selected) {
                Some(item) => Outcome::Run(item.value.clone()),
                None => Outcome::Close,
            };
        }
        if down + up > 0 && !results.is_empty() {
            let n = results.len() as isize;
            let next = (self.selected as isize + down as isize - up as isize).rem_euclid(n);
            self.selected = next as usize;
            self.scroll_to_selected = true;
        }

        let width = theme::PALETTE_WIDTH.min(screen.width() - 40.0);
        let top = pos2(screen.center().x, screen.top() + screen.height() * 0.16);
        let mut clicked = None;
        let id = Id::new(("ferrite_picker", self.placeholder));
        popup::show(ctx, id, top, width, opened_at, |ui| {
            let edit = TextEdit::singleline(&mut self.query)
                .id(id.with("query"))
                .hint_text(self.placeholder)
                .font(theme::ui_font(theme::ROW_FONT_SIZE + 1.0))
                .text_color(theme::text())
                .frame(egui::Frame::NONE)
                .margin(egui::Margin::symmetric(10, 10))
                .desired_width(f32::INFINITY)
                .show(ui);
            edit.response.response.request_focus();
            if edit.response.response.changed() {
                self.selected = 0;
            }
            ui.painter().hline(
                ui.max_rect().x_range(),
                ui.cursor().top() + 4.0,
                theme::divider(),
            );
            ui.add_space(10.0);

            if results.is_empty() {
                ui.add_space(6.0);
                ui.label(egui::RichText::new("  No matches").color(theme::text_dim()));
                ui.add_space(10.0);
                return;
            }
            ScrollArea::vertical()
                .max_height(theme::PALETTE_ROW_HEIGHT * 9.0)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.spacing_mut().item_spacing.y = 2.0;
                    for (i, item) in results.iter().enumerate() {
                        let selected = i == self.selected;
                        if picker_row(ui, item, detail(&item.value), selected) {
                            clicked = Some(item.value.clone());
                        }
                        if selected && std::mem::take(&mut self.scroll_to_selected) {
                            ui.scroll_to_rect(
                                ui.min_rect()
                                    .with_min_y(ui.cursor().top() - theme::PALETTE_ROW_HEIGHT),
                                None,
                            );
                        }
                    }
                });
        });
        match clicked {
            Some(value) => Outcome::Run(value),
            None => Outcome::Open,
        }
    }
}

/// Draws one row; returns true when clicked.
fn picker_row<T>(ui: &mut Ui, item: &Item<T>, detail: Option<String>, selected: bool) -> bool {
    let (rect, response) = ui.allocate_exact_size(
        vec2(ui.available_width(), theme::PALETTE_ROW_HEIGHT),
        Sense::click(),
    );
    let painter = ui.painter();
    if selected {
        painter.rect_filled(rect, theme::CHIP_RADIUS, theme::selection());
    } else if response.hovered() {
        painter.rect_filled(rect, theme::CHIP_RADIUS, theme::hover_fill());
    }
    let galley = painter.layout_job(highlighted(&item.title, &item.matched, selected));
    painter.galley(
        pos2(rect.left() + 14.0, rect.center().y - galley.size().y / 2.0),
        galley,
        theme::text(),
    );
    if let Some(detail) = detail {
        let font = theme::mono_font(theme::STATUS_FONT_SIZE - 1.0);
        let g = painter.layout_no_wrap(detail, font, theme::text_dim());
        let chip = Rect::from_min_size(
            pos2(
                rect.right() - 14.0 - g.size().x - 14.0,
                rect.center().y - 11.0,
            ),
            vec2(g.size().x + 14.0, 22.0),
        );
        painter.rect_filled(chip, 6, theme::with_opacity(theme::text(), 0.07));
        painter.galley(chip.center() - g.size() / 2.0, g, theme::text_dim());
    }
    response.clicked()
}

/// Title with matched characters drawn in `peach`.
pub fn highlighted(title: &str, matched: &[u32], selected: bool) -> LayoutJob {
    let mut job = LayoutJob::default();
    let font = theme::ui_font(theme::ROW_FONT_SIZE);
    let hit = if selected {
        theme::text()
    } else {
        theme::peach()
    };
    for (i, c) in title.chars().enumerate() {
        let is_hit = matched.binary_search(&(i as u32)).is_ok();
        let mut format = TextFormat::simple(font.clone(), if is_hit { hit } else { theme::text() });
        if is_hit && selected {
            format.underline = egui::Stroke::new(1.0, theme::text());
        }
        let mut buf = [0u8; 4];
        job.append(c.encode_utf8(&mut buf), 0.0, format);
    }
    job
}

/// The command palette's items: every action with its title.
pub fn action_items(actions: &[Action]) -> Vec<(Action, String)> {
    actions.iter().map(|a| (*a, a.title().to_owned())).collect()
}

/// Shortcut label for an action.
pub fn shortcut_label(keymap: &Keymap, action: &Action) -> Option<String> {
    keymap.shortcut(*action).map(|c| c.label())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn titles(results: &[Item<Action>]) -> Vec<&str> {
        results.iter().map(|r| r.title.as_str()).collect()
    }

    #[test]
    fn empty_query_lists_everything_in_order() {
        let items = action_items(Action::ALL);
        let r = filter("", &items, &mut Matcher::new(Config::DEFAULT));
        assert_eq!(r.len(), Action::ALL.len());
        assert_eq!(r[0].value, Action::ALL[0]);
    }

    #[test]
    fn fuzzy_query_finds_actions() {
        let items = action_items(Action::ALL);
        let mut m = Matcher::new(Config::DEFAULT);
        let r = filter("preview", &items, &mut m);
        assert_eq!(r[0].value, Action::TogglePreview);
        let r = filter("split", &items, &mut m);
        assert!(titles(&r).iter().any(|t| t.contains("vertically")));
        assert!(titles(&filter("zzzz", &items, &mut m)).is_empty());
        let r = filter("hint", &items, &mut m);
        assert_eq!(r[0].value, Action::HintJump);
    }

    #[test]
    fn matched_indices_point_at_the_query_letters() {
        let items = vec![(1, "Compress to zip".to_owned())];
        let r = filter("comp", &items, &mut Matcher::new(Config::DEFAULT));
        assert_eq!(r[0].matched, [0, 1, 2, 3]);
        let job = highlighted(&r[0].title, &r[0].matched, false);
        assert_eq!(job.text, "Compress to zip");
    }
}
