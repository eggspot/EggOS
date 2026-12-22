//! A picture of boxes a person drags into place, such as the screens in Settings
//! (docs/ux/displays-multiple-v0.6.md section 9): each box has a name and a place in the
//! program's own units, drawn to scale. Dragging one asks the program where it may go
//! ([`crate::tree::Response::Moved`]); the program answers with new boxes.

use crate::canvas::{Canvas, INSET_R4};
use crate::geometry::Rect;
use crate::text::{self, Text};
use crate::theme::Palette;
use crate::widget::{LINE_HEIGHT, Look, focus_ring};

/// The most boxes a picture holds.
pub const MOST_BOXES: usize = 8;

const MARGIN: i32 = 12;
const ROOM: i32 = 3;
const ROOM_OF: i32 = 2;
const PARTS: i32 = 4096;
const GAP: i32 = 1;
const NAME_PADDING: i32 = 6;
const NAME_ROOM: i32 = 2 * NAME_PADDING;

/// One box: its name and its place in the program's units.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PlacedBox {
    pub label: Text<16>,
    pub place: Rect,
}

/// The boxes, the chosen one and the one being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Boxes {
    /// Its name for agents.
    pub name: &'static str,
    held: [PlacedBox; MOST_BOXES],
    count: usize,
    /// The box the keyboard and the program's other controls act on.
    pub selected: usize,
    /// The box marked as the first one: the main screen.
    pub first: usize,
    carried: Option<(i32, i32)>,
}

/// How a picture's units map onto the widget: pixels per [`PARTS`] units, and where the
/// units' (0, 0) is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Fit {
    parts: i32,
    x: i32,
    y: i32,
}

impl Fit {
    fn pixels(&self, units: i32) -> i32 {
        (i64::from(units) * i64::from(self.parts) / i64::from(PARTS)) as i32
    }

    fn units(&self, pixels: i32) -> i32 {
        (i64::from(pixels) * i64::from(PARTS) / i64::from(self.parts.max(1))) as i32
    }
}

impl Boxes {
    /// A picture called `name` with no boxes yet.
    pub fn new(name: &'static str) -> Self {
        Self {
            name,
            held: [PlacedBox::default(); MOST_BOXES],
            count: 0,
            selected: 0,
            first: 0,
            carried: None,
        }
    }

    /// The boxes shown.
    pub fn boxes(&self) -> &[PlacedBox] {
        &self.held[..self.count]
    }

    /// Shows `boxes`, at most [`MOST_BOXES`], the one numbered `first` marked; the chosen box
    /// stays while there is one of its number.
    pub fn show(&mut self, boxes: &[PlacedBox], first: usize) {
        self.count = boxes.len().min(MOST_BOXES);
        self.held[..self.count].copy_from_slice(&boxes[..self.count]);
        self.first = first;
        self.selected = self.selected.min(self.count.saturating_sub(1));
        self.carried = None;
    }

    fn fit(&self, rect: Rect) -> Fit {
        let every = || self.boxes().iter().map(|held| held.place);
        let left = every().map(|place| place.x).min().unwrap_or(0);
        let top = every().map(|place| place.y).min().unwrap_or(0);
        let width = every().map(|place| place.right()).max().unwrap_or(1) - left;
        let height = every().map(|place| place.bottom()).max().unwrap_or(1) - top;
        let parts = |pixels: i32, units: i32| {
            i64::from(pixels - 2 * MARGIN).max(1) * i64::from(PARTS * ROOM_OF)
                / i64::from(units.max(1))
                / i64::from(ROOM)
        };
        let mut fit = Fit {
            parts: parts(rect.width, width).min(parts(rect.height, height)) as i32,
            x: 0,
            y: 0,
        };
        fit.x = rect.x + (rect.width - fit.pixels(width)) / 2 - fit.pixels(left);
        fit.y = rect.y + (rect.height - fit.pixels(height)) / 2 - fit.pixels(top);
        fit
    }

    /// Where box `index` is drawn in a widget at `rect`.
    pub fn box_rect(&self, rect: Rect, index: usize) -> Rect {
        let fit = self.fit(rect);
        let place = self.held[index].place;
        let (left, top) = (fit.x + fit.pixels(place.x), fit.y + fit.pixels(place.y));
        let drawn = Rect::new(
            left + GAP,
            top + GAP,
            fit.x + fit.pixels(place.right()) - left - 2 * GAP,
            fit.y + fit.pixels(place.bottom()) - top - 2 * GAP,
        );
        match self.carried {
            Some((x, y)) if index == self.selected => {
                let last_x = (rect.right() - drawn.width).max(rect.x);
                let last_y = (rect.bottom() - drawn.height).max(rect.y);
                Rect::new(
                    (drawn.x + x).clamp(rect.x, last_x),
                    (drawn.y + y).clamp(rect.y, last_y),
                    drawn.width,
                    drawn.height,
                )
            }
            _ => drawn,
        }
    }

    /// The box at (`x`, `y`) in a widget at `rect`.
    pub fn box_at(&self, rect: Rect, x: i32, y: i32) -> Option<usize> {
        (0..self.count).find(|&index| self.box_rect(rect, index).contains(x, y))
    }

    /// Draws the chosen box `moved` pixels from its place while it is dragged.
    pub fn carry(&mut self, moved: Option<(i32, i32)>) {
        self.carried = moved;
    }

    /// Where the chosen box was dropped in a widget at `rect`, in the program's units; `None`
    /// when it was not dragged.
    pub fn dropped(&self, rect: Rect) -> Option<(i32, i32)> {
        self.carried?;
        let fit = self.fit(rect);
        let drawn = self.box_rect(rect, self.selected);
        Some((
            fit.units(drawn.x - GAP - fit.x),
            fit.units(drawn.y - GAP - fit.y),
        ))
    }

    /// Where the chosen box goes when it is sent to a side of the marked one: `over` -1 for its
    /// left and 1 for its right, `down` -1 for above and 1 for below; `None` for the marked box
    /// itself.
    pub fn beside_first(&self, over: i32, down: i32) -> Option<(i32, i32)> {
        let first = self.boxes().get(self.first)?.place;
        let chosen = self.boxes().get(self.selected)?.place;
        if self.selected == self.first {
            return None;
        }
        let x = match over {
            -1 => first.x - chosen.width,
            0 => first.x,
            _ => first.right(),
        };
        let y = match down {
            -1 => first.y - chosen.height,
            0 => first.y,
            _ => first.bottom(),
        };
        Some((x, y))
    }

    pub(crate) fn paint(&self, canvas: &mut Canvas<'_>, rect: Rect, look: Look) {
        let palette = canvas.palette();
        canvas.rounded(rect, &INSET_R4, palette.progress_track);
        let previous = canvas.narrow(rect);
        let unchosen = (0..self.count).filter(|&index| index != self.selected);
        for index in unchosen.chain(Some(self.selected).filter(|&chosen| chosen < self.count)) {
            self.paint_box(canvas, rect, index, look, &palette);
        }
        canvas.restore(previous);
        if look.focused {
            focus_ring(canvas, rect, 0);
        }
    }

    fn paint_box(
        &self,
        canvas: &mut Canvas<'_>,
        rect: Rect,
        index: usize,
        look: Look,
        palette: &Palette,
    ) {
        let drawn = self.box_rect(rect, index);
        let chosen = index == self.selected && look.enabled;
        let (fill, ink) = match (look.enabled, chosen) {
            (false, _) => (palette.button, palette.text_dim),
            (true, true) => (palette.button_primary, palette.icon_dark),
            (true, false) => (palette.button, palette.text),
        };
        canvas.rounded(drawn, &INSET_R4, fill);
        if index == self.first {
            let bar = Rect::new(drawn.x + 4, drawn.y + 3, drawn.width - 8, 3);
            canvas.fill(bar, ink);
        }
        let label = self.held[index].label;
        let (end, cut) = text::fit(label.as_str(), drawn.width - NAME_ROOM);
        if drawn.height < LINE_HEIGHT || end == 0 {
            return;
        }
        let shown = &label.as_str()[..end];
        let wide = text::width(shown) + if cut { text::width(text::ELLIPSIS) } else { 0 };
        let y = drawn.y + (drawn.height - LINE_HEIGHT) / 2;
        let after = canvas.text(drawn.x + (drawn.width - wide) / 2, y, shown, ink, 1);
        if cut {
            canvas.text(after, y, text::ELLIPSIS, ink, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDGET: Rect = Rect::new(16, 484, 432, 132);

    fn two_screens() -> Boxes {
        let mut boxes = Boxes::new("Screen positions");
        boxes.show(
            &[
                PlacedBox {
                    label: "Built-in".into(),
                    place: Rect::new(0, 0, 1280, 800),
                },
                PlacedBox {
                    label: "HDMI 1".into(),
                    place: Rect::new(1280, 0, 1920, 1080),
                },
            ],
            0,
        );
        boxes.selected = 1;
        boxes
    }

    #[test]
    fn boxes_are_drawn_to_scale_side_by_side_inside_the_widget() {
        let boxes = two_screens();
        let (first, second) = (boxes.box_rect(WIDGET, 0), boxes.box_rect(WIDGET, 1));
        assert!(first.right() <= second.x);
        assert!(first.width < second.width);
        assert_eq!(first.y, second.y);
        assert!(first.x >= WIDGET.x && second.right() <= WIDGET.right());
        assert_eq!(boxes.box_at(WIDGET, second.x + 4, second.y + 4), Some(1));
        assert_eq!(boxes.box_at(WIDGET, WIDGET.x, WIDGET.y), None);
    }

    #[test]
    fn a_dragged_box_is_dropped_in_the_programs_units() {
        let mut boxes = two_screens();
        assert_eq!(boxes.dropped(WIDGET), None);
        let start = boxes.box_rect(WIDGET, 1);
        let first = boxes.box_rect(WIDGET, 0);
        boxes.carry(Some((first.x - start.x, 20)));
        let (x, y) = boxes.dropped(WIDGET).unwrap();
        assert!(x.abs() < 40, "{x}");
        assert!(y > 200, "{y}");
        boxes.carry(Some((10_000, 0)));
        assert_eq!(boxes.box_rect(WIDGET, 1).right(), WIDGET.right());
    }

    #[test]
    fn the_keyboard_sends_a_box_to_a_side_of_the_marked_one() {
        let mut boxes = two_screens();
        assert_eq!(boxes.beside_first(-1, 0), Some((-1920, 0)));
        assert_eq!(boxes.beside_first(0, 1), Some((0, 800)));
        boxes.selected = 0;
        assert_eq!(boxes.beside_first(1, 0), None);
    }
}
