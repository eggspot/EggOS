//! A widget tree as an element tree for an agent (D161, docs/windows.md "Element trees"): each
//! shown widget is one element, and each option, card and shown list row one more below it.
//! Widget `i` is element `(i + 1) * 100`, its part `p` element `(i + 1) * 100 + p + 1`, so an id
//! stays the same while the window keeps its widgets. A menu's entries inside submenus, and the
//! menu bar's `More` title, take ids from a range of their own (bit 31 set), made from the
//! widget, the title and the path of entry positions (D705). Acting on an element does what a
//! click or the keyboard does to it, and answers with the same [`Response`] a person's input
//! gives.

use super::{ROOT_ELEMENT, Response, WidgetId, WidgetTree};
use crate::geometry::Rect;
use crate::menu::{Entry, ItemParts, Mark, Menu, plain_label};
use crate::table::ROW_PART;
use crate::text::Text;
use crate::widget::{Kind, MAX_COLUMNS, MAX_MENUS, card_rect, radio_rect};
use eggos_element_tree::{Action, Bounds, Element, Outcome, Role, TreeWriter, flags};

const PER_WIDGET: u32 = 100;
const LAST_PART: usize = PER_WIDGET as usize - 2;
const MENU_ENTRY_PART: usize = MAX_MENUS;
const MENU_ENTRIES: usize = crate::menu::MAX_ENTRIES;
const VALUE_BYTES: usize = eggos_element_tree::MAX_LABEL_BYTES;
const CUT_VALUE: usize = 252;
const NESTED: u32 = 1 << 31;
const NESTED_WIDGET_SHIFT: u32 = 22;
const NESTED_WIDGET_MASK: u32 = 0x1FF;
const NESTED_TITLE_SHIFT: u32 = 19;
const NESTED_TITLE_MASK: u32 = 0x7;
const NESTED_STEP_SHIFTS: [u32; MAX_PATH] = [14, 9, 4];
const NESTED_STEP_MASK: u32 = 0x1F;
const MORE_TITLE: usize = 7;
/// The first element id a program's own elements take: past every widget's and below the menus'
/// nested range.
pub const EXTRA_ELEMENTS: u32 = 1 << 30;
/// The most entry positions from a title's menu to a nested entry: three levels.
pub const MAX_PATH: usize = 3;

/// The element id of the entry at `path` (its positions from the menu of title `title`, the
/// first being a submenu row of that menu) of widget `id`'s menus, or of the menu bar's `More`
/// title for an empty path and title [`MORE_TITLE`]; none for a widget past the range's 512.
fn nested_element(id: WidgetId, title: usize, path: &[usize]) -> Option<u32> {
    let widget = id.index() as u32;
    if widget > NESTED_WIDGET_MASK || title as u32 > NESTED_TITLE_MASK || path.len() > MAX_PATH {
        return None;
    }
    let mut element = NESTED | widget << NESTED_WIDGET_SHIFT | (title as u32) << NESTED_TITLE_SHIFT;
    for (step, &position) in path.iter().enumerate() {
        let value = position as u32 + 1;
        if value > NESTED_STEP_MASK {
            return None;
        }
        element |= value << NESTED_STEP_SHIFTS[step];
    }
    Some(element)
}

/// What a nested element id names: the widget, the title, and the path with its length.
fn nested_of(element: u32) -> Option<(WidgetId, usize, [usize; MAX_PATH], usize)> {
    if element & NESTED == 0 {
        return None;
    }
    let widget = (element >> NESTED_WIDGET_SHIFT) & NESTED_WIDGET_MASK;
    let title = ((element >> NESTED_TITLE_SHIFT) & NESTED_TITLE_MASK) as usize;
    let mut path = [0; MAX_PATH];
    let mut length = 0;
    for shift in NESTED_STEP_SHIFTS {
        match (element >> shift) & NESTED_STEP_MASK {
            0 => break,
            value => {
                path[length] = value as usize - 1;
                length += 1;
            }
        }
    }
    Some((WidgetId(widget as u16), title, path, length))
}

fn bar_entry_part(title: usize, entry: usize) -> usize {
    MENU_ENTRY_PART + title * MENU_ENTRIES + entry
}

fn bar_entry_of(part: usize) -> Option<(usize, usize)> {
    let entry = part.checked_sub(MENU_ENTRY_PART)?;
    Some((entry / MENU_ENTRIES, entry % MENU_ENTRIES))
}

fn cut_value(text: &str) -> Text<VALUE_BYTES> {
    if text.len() <= VALUE_BYTES {
        return Text::from(text);
    }
    let mut end = CUT_VALUE;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut value = Text::from(&text[..end]);
    value.push_str("...");
    value
}

/// What [`describe_entries`] needs besides the menu: the element id of the entry at a path,
/// the window for the submenus' places, the marks the program set, and the flags every entry
/// carries.
struct EntriesContext<'a> {
    element: &'a dyn Fn(&[usize]) -> Option<u32>,
    window: Rect,
    mark: &'a dyn Fn(u8) -> Option<bool>,
    disabled: u16,
    open: &'a dyn Fn(&[usize]) -> bool,
}

/// Lists `menu`'s entries under `parent`, the menu's own position path being `above`, and the
/// entries of every submenu it may open under their row, open or not, so an agent reaches a
/// nested item directly.
fn describe_entries(
    menu: &Menu,
    parent: u32,
    above: &[usize],
    context: &EntriesContext<'_>,
    tree: &mut TreeWriter<'_>,
) -> bool {
    let mut path = [0; MAX_PATH];
    path[..above.len()].copy_from_slice(above);
    let here = above.len();
    menu.entries().iter().enumerate().all(|(index, entry)| {
        path[here] = index;
        let own = &path[..=here];
        if let Entry::Submenu { label, .. } = entry {
            let Some(id) = (context.element)(own) else {
                return true;
            };
            let name = plain_label(label);
            let opens = menu.submenu(index);
            let expanded = if (context.open)(own) {
                flags::EXPANDED
            } else {
                0
            };
            let flags = context.disabled
                | flags::EXPANDABLE
                | expanded
                | if opens.is_some() { 0 } else { flags::DISABLED };
            let pushed = tree.push(
                &Element::new(id, parent, Role::MenuItem, bounds(menu.entry_rect(index)))
                    .named(name.as_str().as_bytes())
                    .flagged(flags),
            );
            return pushed
                && match opens {
                    Some(entries) if here + 1 < MAX_PATH => {
                        let nested = Menu::beside(menu, index, entries, context.window)
                            .with_marks(context.mark);
                        describe_entries(&nested, id, own, context, tree)
                    }
                    _ => true,
                };
        }
        let Some(ItemParts {
            label,
            key,
            enabled,
            mark,
            ..
        }) = entry.item()
        else {
            return true;
        };
        let Some(id) = (context.element)(own) else {
            return true;
        };
        let name = plain_label(label);
        let marked = match mark {
            Some(Mark::Check(true)) => flags::CHECKED,
            Some(Mark::Radio(true)) => flags::SELECTED,
            _ => 0,
        };
        let flags = context.disabled | marked | if enabled { 0 } else { flags::DISABLED };
        tree.push(
            &Element::new(id, parent, Role::MenuItem, bounds(menu.entry_rect(index)))
                .named(name.as_str().as_bytes())
                .valued(key.as_bytes())
                .flagged(flags),
        )
    })
}

fn row_value<const N: usize>(table: &crate::table::Table, row: usize, out: &mut Text<N>) {
    for (position, column) in table.visual_columns().enumerate() {
        if position > 0 {
            out.push_str("\t");
        }
        out.push_str(table.cell_text(row, column).as_str());
    }
}

fn bounds(rect: Rect) -> Bounds {
    Bounds::new(rect.x, rect.y, rect.width, rect.height)
}

fn decimal(value: u32, digits: &mut [u8; 10]) -> &[u8] {
    let mut at = digits.len();
    let mut rest = value;
    loop {
        at -= 1;
        digits[at] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            return &digits[at..];
        }
    }
}

/// The element id of widget `id`.
pub fn element_of(id: WidgetId) -> u32 {
    (id.index() as u32 + 1) * PER_WIDGET
}

fn part_element(id: WidgetId, part: usize) -> u32 {
    element_of(id) + part as u32 + 1
}

fn names_a_control(kind: &Kind) -> bool {
    matches!(
        kind,
        Kind::Button { .. } | Kind::MenuButton(_) | Kind::Checkbox { .. }
    )
}

fn for_agents(person_only: bool, text: &[u8]) -> &[u8] {
    match person_only {
        true => b"",
        false => text,
    }
}

impl<const N: usize, const A: usize> WidgetTree<N, A> {
    fn widget_of(&self, element: u32) -> Option<(WidgetId, Option<usize>)> {
        let index = (element / PER_WIDGET).checked_sub(1)? as usize;
        if index >= self.count {
            return None;
        }
        let part = (element % PER_WIDGET)
            .checked_sub(1)
            .map(|part| part as usize);
        Some((WidgetId(index as u16), part))
    }

    fn flags_of(&self, id: WidgetId) -> u16 {
        let mut flags = 0;
        if self.focusable(id) {
            flags |= flags::FOCUSABLE;
        }
        if self.focus == Some(id) && self.window_focused {
            flags |= flags::FOCUSED;
        }
        if self.node(id).is_some_and(|node| !node.enabled) {
            flags |= flags::DISABLED;
        }
        if self.is_person_only(id) {
            flags |= flags::PERSON_ONLY;
        }
        flags
    }

    /// Writes every shown widget, with its options, cards and shown rows, below element
    /// `ROOT_ELEMENT`; stops when `tree` is full.
    pub fn describe(&self, tree: &mut TreeWriter<'_>) {
        for id in self.ids() {
            let Some(node) = self.node(id) else {
                continue;
            };
            if !self.is_shown(id) {
                continue;
            }
            let parent = node.parent.map_or(ROOT_ELEMENT, element_of);
            let here = Element::new(element_of(id), parent, Role::Group, bounds(node.rect))
                .flagged(self.flags_of(id));
            let mut digits = [0u8; 10];
            let mut range = crate::text::Text::<48>::new();
            let mut value = Text::<VALUE_BYTES>::new();
            let element = match &node.kind {
                Kind::Panel { .. } | Kind::Column { .. } | Kind::ScrollView { .. } => here,
                Kind::Label { text, .. } => Element {
                    role: Role::Label,
                    ..here.named(for_agents(node.person_only, text.as_str().as_bytes()))
                },
                Kind::Button { text, primary } => {
                    let default = *primary || self.default_button == Some(id);
                    Element {
                        role: Role::Button,
                        ..here.named(text.as_str().as_bytes())
                    }
                    .flagged(if default { flags::DEFAULT } else { 0 })
                }
                Kind::Checkbox { text, checked } => Element {
                    role: Role::Checkbox,
                    ..here.named(text.as_str().as_bytes())
                }
                .flagged(if *checked { flags::CHECKED } else { 0 }),
                Kind::Radios { .. } | Kind::Cards { .. } => Element {
                    role: Role::RadioGroup,
                    ..here
                },
                Kind::List(_) => Element {
                    role: Role::List,
                    ..here
                },
                Kind::TextField(field) => Element {
                    role: Role::TextField,
                    ..here
                        .named(field.placeholder.as_bytes())
                        .valued(for_agents(node.person_only, field.text.as_str().as_bytes()))
                },
                Kind::Progress { permille } => Element {
                    role: Role::Progress,
                    ..here.valued(for_agents(
                        node.person_only,
                        decimal(u32::from(*permille), &mut digits),
                    ))
                },
                Kind::Slider(slider) => {
                    let _ = core::fmt::Write::write_fmt(
                        &mut range,
                        format_args!(
                            "{} {}..{} by {}",
                            slider.value, slider.min, slider.max, slider.step
                        ),
                    );
                    Element {
                        role: Role::Slider,
                        ..here
                            .named(slider.name.as_bytes())
                            .valued(for_agents(node.person_only, range.as_str().as_bytes()))
                    }
                }
                Kind::Dropdown(dropdown) => Element {
                    role: Role::ComboBox,
                    ..here.named(dropdown.name.as_bytes()).valued(for_agents(
                        node.person_only,
                        dropdown
                            .options
                            .get(dropdown.selected)
                            .map_or(&b""[..], |option| option.as_bytes()),
                    ))
                },
                Kind::Boxes(boxes) => Element {
                    role: Role::List,
                    ..here.named(boxes.name.as_bytes())
                },
                Kind::Custom { .. } => Element {
                    role: Role::Graphic,
                    ..here
                },
                Kind::Row { .. } => Element {
                    role: Role::ListItem,
                    ..here
                },
                Kind::Tooltip(tooltip) => Element {
                    role: Role::Tooltip,
                    ..here
                        .named(tooltip.text.as_str().as_bytes())
                        .valued(tooltip.shortcut.as_str().as_bytes())
                },
                Kind::MenuBar(bar) => {
                    if let Some(open) = bar.open {
                        value = Text::from(plain_label(bar.titles[open]).as_str());
                    }
                    Element {
                        role: Role::MenuBar,
                        ..here.named(b"Menu").valued(value.as_str().as_bytes())
                    }
                    .flagged(if bar.open.is_some() {
                        flags::EXPANDED
                    } else {
                        0
                    })
                }
                Kind::MenuButton(button) => Element {
                    role: Role::Button,
                    ..here.named(button.text.as_str().as_bytes())
                }
                .flagged(if button.open { flags::EXPANDED } else { 0 }),
                Kind::Table(table) => {
                    let _ = match table.rows {
                        0 => core::fmt::Write::write_str(&mut range, "0 rows"),
                        rows => core::fmt::Write::write_fmt(
                            &mut range,
                            format_args!("row {} of {}", table.selected + 1, rows),
                        ),
                    };
                    if table.cell_focus {
                        let _ = core::fmt::Write::write_fmt(
                            &mut range,
                            format_args!(", column {}", table.column + 1),
                        );
                    }
                    if table.selection.is_some() {
                        let _ = core::fmt::Write::write_fmt(
                            &mut range,
                            format_args!(", {} selected", table.selected_count),
                        );
                    }
                    Element {
                        role: Role::Table,
                        ..here
                            .named(table.name.as_bytes())
                            .valued(range.as_str().as_bytes())
                    }
                }
                Kind::Outline(outline) => {
                    let _ = match outline.rows {
                        0 => core::fmt::Write::write_str(&mut range, "0 rows"),
                        rows => core::fmt::Write::write_fmt(
                            &mut range,
                            format_args!("row {} of {}", outline.selected + 1, rows),
                        ),
                    };
                    Element {
                        role: Role::Tree,
                        ..here
                            .named(outline.name.as_bytes())
                            .valued(range.as_str().as_bytes())
                    }
                }
                Kind::TextArea(area) => {
                    let text = self.stores.get(area.store).map_or("", |store| store.text());
                    value = cut_value(text);
                    Element {
                        role: Role::TextArea,
                        ..here
                            .named(area.placeholder.as_bytes())
                            .valued(for_agents(node.person_only, value.as_str().as_bytes()))
                    }
                }
            };
            let element = match node.accessible_name.is_empty() {
                true => element,
                false => element.named(match names_a_control(&node.kind) {
                    true => node.accessible_name.as_str().as_bytes(),
                    false => for_agents(node.person_only, node.accessible_name.as_str().as_bytes()),
                }),
            };
            let element = match node.accessible_value.is_empty() {
                true => element,
                false => element.valued(for_agents(
                    node.person_only,
                    node.accessible_value.as_str().as_bytes(),
                )),
            };
            if !tree.push(&element) || !self.describe_parts(id, tree) {
                return;
            }
        }
    }

    fn describe_bar(
        &self,
        id: WidgetId,
        bar: &crate::menu::Bar,
        rect: Rect,
        disabled: u16,
        tree: &mut TreeWriter<'_>,
    ) -> bool {
        let window = Rect::new(0, 0, self.size.0, self.size.1);
        let mark = |entry| self.mark_of(id, entry);
        if bar.overflows(rect)
            && let Some(more) = nested_element(id, MORE_TITLE, &[])
        {
            let open = bar.open == Some(bar.overflow_index());
            let element = Element::new(
                more,
                element_of(id),
                Role::MenuItem,
                bounds(bar.title_rect(rect, bar.overflow_index())),
            )
            .named(b"More")
            .flagged(disabled | flags::EXPANDABLE | if open { flags::EXPANDED } else { 0 });
            if !tree.push(&element) {
                return false;
            }
        }
        (0..bar.count).all(|title| {
            let name = plain_label(bar.titles[title]);
            let open = bar.open == Some(title);
            let title_rect = bar.title_rect(rect, title);
            let element = Element::new(
                part_element(id, title),
                element_of(id),
                Role::MenuItem,
                bounds(title_rect),
            )
            .named(name.as_str().as_bytes())
            .flagged(disabled | if open { flags::EXPANDED } else { 0 });
            let menu = Menu::new(bar.menus[title], title_rect.x, rect.bottom() + 1, window)
                .with_marks(mark);
            let parent = part_element(id, title);
            let element_at = |path: &[usize]| match path {
                [entry] => {
                    let part = bar_entry_part(title, *entry);
                    (part <= LAST_PART).then(|| part_element(id, part))
                }
                _ => nested_element(id, title, path),
            };
            let open_at = |path: &[usize]| open && self.submenu_open_at(id, path);
            let context = EntriesContext {
                element: &element_at,
                window,
                mark: &mark,
                disabled,
                open: &open_at,
            };
            tree.push(&element) && describe_entries(&menu, parent, &[], &context, tree)
        })
    }

    fn describe_parts(&self, id: WidgetId, tree: &mut TreeWriter<'_>) -> bool {
        let Some(node) = self.node(id) else {
            return true;
        };
        let disabled = match (node.enabled, node.person_only) {
            (true, false) => 0,
            (false, false) => flags::DISABLED,
            (true, true) => flags::PERSON_ONLY,
            (false, true) => flags::DISABLED | flags::PERSON_ONLY,
        };
        let part = |part: usize, role: Role, rect: Rect, name: &'static str, selected: bool| {
            Element::new(part_element(id, part), element_of(id), role, bounds(rect))
                .named(name.as_bytes())
                .flagged(disabled | if selected { flags::SELECTED } else { 0 })
        };
        match &node.kind {
            Kind::Radios {
                options,
                count,
                selected,
                ..
            } => (0..*count).all(|index| {
                let rect = radio_rect(&node.kind, node.rect, index);
                tree.push(&part(
                    index,
                    Role::Radio,
                    rect,
                    options[index],
                    index == *selected,
                ))
            }),
            Kind::Cards {
                labels,
                count,
                selected,
                ..
            } => (0..*count).all(|index| {
                let rect = card_rect(&node.kind, node.rect, index);
                tree.push(&part(
                    index,
                    Role::Radio,
                    rect,
                    labels[index],
                    index == *selected,
                ))
            }),
            Kind::Boxes(boxes) => boxes.boxes().iter().enumerate().all(|(index, held)| {
                let mut corner = Text::<VALUE_BYTES>::new();
                let _ = core::fmt::Write::write_fmt(
                    &mut corner,
                    format_args!("{},{}", held.place.x, held.place.y),
                );
                let rect = boxes.box_rect(node.rect, index);
                let chosen = index == boxes.selected;
                tree.push(
                    &part(index, Role::ListItem, rect, "", chosen)
                        .named(held.label.as_str().as_bytes())
                        .valued(corner.as_str().as_bytes()),
                )
            }),
            Kind::MenuBar(bar) => self.describe_bar(id, bar, node.rect, disabled, tree),
            Kind::MenuButton(button) => {
                let window = Rect::new(0, 0, self.size.0, self.size.1);
                let mark = |entry| self.mark_of(id, entry);
                let menu = button.menu(node.rect, window).with_marks(mark);
                let element_at = |path: &[usize]| match path {
                    [entry] => Some(part_element(id, *entry)),
                    _ => nested_element(id, 0, path),
                };
                let open_at = |path: &[usize]| self.submenu_open_at(id, path);
                let context = EntriesContext {
                    element: &element_at,
                    window,
                    mark: &mark,
                    disabled,
                    open: &open_at,
                };
                describe_entries(&menu, element_of(id), &[], &context, tree)
            }
            Kind::Table(table) => {
                let columns = table.visual_columns().all(|column| {
                    let held = table.columns[column];
                    let left = table.column_x(node.rect, column);
                    let sorted = table.sort.filter(|(sorted, _)| *sorted == column);
                    let rect = Rect::new(
                        left,
                        node.rect.y,
                        held.width,
                        crate::widget::TABLE_HEADER_HEIGHT,
                    );
                    tree.push(
                        &part(
                            column,
                            Role::ColumnHeader,
                            rect,
                            held.title,
                            sorted.is_some(),
                        )
                        .valued(sorted.map_or(&b""[..], |(_, order)| order.name().as_bytes())),
                    )
                });
                let shown = table.shown_rows(node.rect);
                let first = shown.start;
                columns
                    && shown.take(LAST_PART + 1 - ROW_PART).all(|row| {
                        let mut name = Text::<64>::new();
                        let first = table.visual_columns().next().unwrap_or(0);
                        name.push_str(table.cell_text(row, first).as_str());
                        let mut cells = Text::<VALUE_BYTES>::new();
                        row_value(table, row, &mut cells);
                        let rect = table.row_rect(node.rect, row);
                        let element = Element::new(
                            part_element(id, ROW_PART + row - first),
                            element_of(id),
                            Role::Row,
                            bounds(rect),
                        )
                        .named(for_agents(node.person_only, name.as_str().as_bytes()))
                        .valued(for_agents(node.person_only, cells.as_str().as_bytes()))
                        .flagged(
                            disabled
                                | if table.is_row_selected(row) {
                                    flags::SELECTED
                                } else {
                                    0
                                },
                        );
                        tree.push(&element)
                    })
            }
            Kind::Outline(outline) => {
                let shown = outline.shown_rows(node.rect);
                let first = shown.start;
                shown.take(LAST_PART + 1).all(|row| {
                    let held = outline.row_of(row);
                    let path = outline.path_of(row);
                    let mut state = disabled;
                    if row == outline.selected {
                        state |= flags::SELECTED;
                    }
                    if held.expandable {
                        state |= flags::EXPANDABLE;
                    }
                    if held.expanded {
                        state |= flags::EXPANDED;
                    }
                    let element = Element::new(
                        part_element(id, row - first),
                        element_of(id),
                        Role::TreeItem,
                        bounds(outline.row_rect(node.rect, row)),
                    )
                    .named(for_agents(node.person_only, held.text.as_str().as_bytes()))
                    .valued(for_agents(node.person_only, path.as_str().as_bytes()))
                    .flagged(state);
                    tree.push(&element)
                })
            }
            Kind::List(list) => list.shown_items().enumerate().all(|(row, item)| {
                let rect = Rect::new(
                    node.rect.x,
                    node.rect.y + row as i32 * list.row_height - list.offset,
                    node.rect.width,
                    list.row_height,
                );
                let name = list.items[item];
                tree.push(&part(
                    item,
                    Role::ListItem,
                    rect,
                    name,
                    item == list.selected,
                ))
            }),
            _ => true,
        }
    }

    fn act_on_nested(
        &mut self,
        id: WidgetId,
        title: usize,
        path: &[usize],
        action: Action,
    ) -> (Outcome, Response) {
        let Some(node) = self.node(id) else {
            return (Outcome::NoSuchElement, Response::Nothing);
        };
        let (kind, person_only, enabled) = (node.kind, node.person_only, node.enabled);
        let rect = node.rect;
        if !self.is_shown(id) || id.index() >= self.count {
            return (Outcome::NoSuchElement, Response::Nothing);
        }
        if title == MORE_TITLE && path.is_empty() {
            let Kind::MenuBar(bar) = kind else {
                return (Outcome::NoSuchElement, Response::Nothing);
            };
            if !bar.overflows(rect) {
                return (Outcome::NoSuchElement, Response::Nothing);
            }
            if person_only {
                return (Outcome::NotSupported, Response::Nothing);
            }
            if !enabled {
                return (Outcome::Disabled, Response::Nothing);
            }
            return match action {
                Action::Invoke => {
                    self.toggle_menu(id, bar.overflow_index());
                    (Outcome::Done, Response::Nothing)
                }
                _ => (Outcome::NotSupported, Response::Nothing),
            };
        }
        let Some(entry) = self.nested_entry(id, title, path) else {
            return (Outcome::NoSuchElement, Response::Nothing);
        };
        if person_only {
            return (Outcome::NotSupported, Response::Nothing);
        }
        if !enabled {
            return (Outcome::Disabled, Response::Nothing);
        }
        match (action, entry) {
            (Action::Invoke, Entry::Submenu { enabled: true, .. }) => {
                self.toggle_submenu_by_agent(id, title, path);
                (Outcome::Done, Response::Nothing)
            }
            (Action::Invoke, Entry::Submenu { .. }) => (Outcome::Disabled, Response::Nothing),
            (Action::Invoke, entry) => match entry.item() {
                Some(item) if item.enabled => {
                    if self.menu == Some(id) {
                        self.close_menu();
                    }
                    (Outcome::Done, Response::Invoked(id, item.id))
                }
                Some(_) => (Outcome::Disabled, Response::Nothing),
                None => (Outcome::NotSupported, Response::Nothing),
            },
            _ => (Outcome::NotSupported, Response::Nothing),
        }
    }

    fn invoke_by_agent(&mut self, id: WidgetId, menu: usize, entry: usize) -> (Outcome, Response) {
        match self.invoke_entry(id, menu, entry) {
            Response::Nothing => (Outcome::Disabled, Response::Nothing),
            response => (Outcome::Done, response),
        }
    }

    fn table_column_width(&self, id: WidgetId, column: usize) -> Option<i32> {
        match self.kind(id)? {
            Kind::Table(table) => table.columns.get(column).map(|held| held.width),
            _ => None,
        }
    }

    /// Does `action` to `element` for an agent, as a person's click or keys would, with `text`
    /// for [`Action::SetText`]; returns the outcome and the response the program acts on.
    pub fn act(
        &mut self,
        element: u32,
        action: Action,
        text: &str,
        now_ms: u32,
    ) -> (Outcome, Response) {
        if let Some((id, title, path, length)) = nested_of(element) {
            return self.act_on_nested(id, title, &path[..length], action);
        }
        let Some((id, part)) = self.widget_of(element) else {
            return (Outcome::NoSuchElement, Response::Nothing);
        };
        let Some(node) = self.node(id) else {
            return (Outcome::NoSuchElement, Response::Nothing);
        };
        let kind = node.kind;
        let parts = match &kind {
            Kind::Radios { count, .. } | Kind::Cards { count, .. } => *count,
            Kind::List(list) => list.items.len(),
            Kind::Boxes(boxes) => boxes.boxes().len(),
            _ => 0,
        };
        let shown_part = match (&kind, part) {
            (_, None) => true,
            (Kind::List(list), Some(item)) => list.row_of(item).is_some(),
            (Kind::MenuBar(bar), Some(part)) => match bar_entry_of(part) {
                None => part < bar.count,
                Some((title, entry)) => title < bar.count && entry < bar.menus[title].len(),
            },
            (Kind::MenuButton(button), Some(part)) => part < button.entries.len(),
            (Kind::Outline(outline), Some(part)) => self
                .rect(id)
                .is_some_and(|rect| part < outline.shown_rows(rect).len()),
            (Kind::Table(table), Some(part)) => match part.checked_sub(ROW_PART) {
                None => part < table.column_count.min(MAX_COLUMNS),
                Some(row) => self
                    .rect(id)
                    .is_some_and(|rect| row < table.shown_rows(rect).len()),
            },
            (_, Some(part)) => part < parts,
        };
        if !self.is_shown(id) || !shown_part {
            return (Outcome::NoSuchElement, Response::Nothing);
        }
        if node.person_only {
            return (Outcome::NotSupported, Response::Nothing);
        }
        if !node.enabled {
            return (Outcome::Disabled, Response::Nothing);
        }
        match (action, &kind, part) {
            (Action::Focus, _, None) if self.focusable(id) => {
                self.set_focus(Some(id), now_ms);
                (Outcome::Done, Response::Nothing)
            }
            (Action::Invoke, Kind::Button { .. } | Kind::Row { .. }, None) => {
                (Outcome::Done, Response::Activated(id))
            }
            (Action::Invoke | Action::Select, Kind::Checkbox { .. }, None) => {
                (Outcome::Done, self.activate(id, 0))
            }
            (
                Action::Invoke | Action::Select,
                Kind::Radios { .. } | Kind::Cards { .. },
                Some(p),
            ) => (Outcome::Done, self.activate(id, p)),
            (Action::Select, Kind::List(list), Some(item)) => {
                if list.selected == item {
                    return (Outcome::Done, Response::Nothing);
                }
                self.set_selected(id, item);
                (Outcome::Done, Response::Chosen(id, item))
            }
            (Action::Select, Kind::Boxes(boxes), Some(index)) => {
                if boxes.selected == index {
                    return (Outcome::Done, Response::Nothing);
                }
                self.set_selected(id, index);
                (Outcome::Done, Response::Chosen(id, index))
            }
            (Action::SetText, Kind::Boxes(_), Some(index)) => {
                let corner = text
                    .split_once(',')
                    .and_then(|(x, y)| Some((x.trim().parse().ok()?, y.trim().parse().ok()?)));
                match corner {
                    Some(place) => {
                        self.set_selected(id, index);
                        (Outcome::Done, Response::Moved(id, index, place))
                    }
                    None => (Outcome::NotSupported, Response::Nothing),
                }
            }
            (Action::Invoke, Kind::List(_), Some(item)) => {
                self.set_selected(id, item);
                (Outcome::Done, Response::Opened(id, item))
            }
            (Action::SetText, Kind::Dropdown(dropdown), None) => {
                match dropdown.options.iter().position(|option| *option == text) {
                    Some(option) => (Outcome::Done, self.choose_option(id, option)),
                    None => (Outcome::NotSupported, Response::Nothing),
                }
            }
            (Action::SetText, Kind::Slider(_), None) => match text.trim().parse::<i32>() {
                Ok(wanted) => (Outcome::Done, self.adjust(id, wanted)),
                Err(_) => (Outcome::NotSupported, Response::Nothing),
            },
            (Action::SetText, Kind::TextField(_) | Kind::TextArea(_), None) => {
                self.set_text(id, text);
                (Outcome::Done, Response::Edited(id))
            }
            (Action::Invoke, Kind::MenuBar(_), Some(part)) => match bar_entry_of(part) {
                None => {
                    self.toggle_menu(id, part);
                    (Outcome::Done, Response::Nothing)
                }
                Some((title, entry)) => self.invoke_by_agent(id, title, entry),
            },
            (Action::Invoke, Kind::MenuButton(_), None) => {
                self.toggle_menu(id, 0);
                (Outcome::Done, Response::Nothing)
            }
            (Action::Invoke, Kind::MenuButton(_), Some(entry)) => {
                self.invoke_by_agent(id, 0, entry)
            }
            (Action::SetText, Kind::Outline(outline), None) => match text.trim().parse::<usize>() {
                Ok(row) if row >= 1 && row <= outline.rows => {
                    (Outcome::Done, self.select_outline_row(id, row - 1))
                }
                Ok(_) => (Outcome::Done, Response::Nothing),
                Err(_) => (Outcome::NotSupported, Response::Nothing),
            },
            (action @ (Action::Select | Action::Invoke), Kind::Outline(outline), Some(part)) => {
                let Some(rect) = self.rect(id) else {
                    return (Outcome::NoSuchElement, Response::Nothing);
                };
                let row = outline.shown_rows(rect).start + part;
                match action {
                    Action::Select => (Outcome::Done, self.select_outline_row(id, row)),
                    _ => (Outcome::Done, self.toggle_outline_row(id, row)),
                }
            }
            (Action::SetText, Kind::Table(table), None) => match text.trim().parse::<usize>() {
                Ok(row) if row >= 1 && row <= table.rows => {
                    (Outcome::Done, self.select_row(id, row - 1))
                }
                Ok(_) => (Outcome::Done, Response::Nothing),
                Err(_) => self.table_text_by_agent(id, &table, text.trim()),
            },
            (action, Kind::Table(table), Some(part)) => {
                let Some(rect) = self.rect(id) else {
                    return (Outcome::NoSuchElement, Response::Nothing);
                };
                match (action, part.checked_sub(ROW_PART)) {
                    (Action::Invoke, None) if table.columns[part].sortable => {
                        (Outcome::Done, self.header_clicked(id, part))
                    }
                    (Action::SetText, None) if text.trim() == "fit" => {
                        let before = table.columns[part].width;
                        let width = table.fit_width(rect, part);
                        self.set_column_width(id, part, width);
                        match width == before {
                            true => (Outcome::Done, Response::Nothing),
                            false => (Outcome::Done, Response::ColumnResized(id, part, width)),
                        }
                    }
                    (Action::SetText, None) if text.trim().starts_with("move ") => {
                        match text.trim()["move ".len()..].trim().parse::<usize>() {
                            Ok(position) if position >= 1 && position <= table.column_count => (
                                Outcome::Done,
                                self.move_column_by_agent(id, part, position - 1),
                            ),
                            _ => (Outcome::NotSupported, Response::Nothing),
                        }
                    }
                    (Action::SetText, None) => match text.trim().parse::<i32>() {
                        Ok(width) => {
                            let before = table.columns[part].width;
                            self.set_column_width(id, part, width);
                            let after = self.table_column_width(id, part).unwrap_or(before);
                            match after == before {
                                true => (Outcome::Done, Response::Nothing),
                                false => (Outcome::Done, Response::ColumnResized(id, part, after)),
                            }
                        }
                        Err(_) => (Outcome::NotSupported, Response::Nothing),
                    },
                    (Action::Select, Some(shown)) => {
                        let row = table.shown_rows(rect).start + shown;
                        (Outcome::Done, self.select_row(id, row))
                    }
                    (Action::Invoke, Some(shown)) => {
                        let row = table.shown_rows(rect).start + shown;
                        self.select_row(id, row);
                        (Outcome::Done, Response::Opened(id, row))
                    }
                    _ => (Outcome::NotSupported, Response::Nothing),
                }
            }
            _ => (Outcome::NotSupported, Response::Nothing),
        }
    }

    fn table_text_by_agent(
        &mut self,
        id: WidgetId,
        table: &crate::table::Table,
        text: &str,
    ) -> (Outcome, Response) {
        use crate::table::SelectionChange;
        let mut words = text.split_ascii_whitespace();
        let command = words.next().unwrap_or("");
        let mut number = || {
            words
                .next()
                .and_then(|word| word.parse::<usize>().ok())
                .filter(|&row| row >= 1)
                .map(|row| row - 1)
        };
        if command == "column" && table.cell_focus {
            return match number().filter(|&column| column < table.column_count) {
                Some(column) => (Outcome::Done, self.focus_cell_by_agent(id, column)),
                None => (Outcome::Done, Response::Nothing),
            };
        }
        if table.selection.is_none() {
            return (Outcome::NotSupported, Response::Nothing);
        }
        let last = table.rows.saturating_sub(1);
        let change = match command {
            "all" => SelectionChange::All,
            "none" => SelectionChange::Clear,
            "toggle" => match number() {
                Some(row) => SelectionChange::Toggle(row.min(last)),
                None => return (Outcome::NotSupported, Response::Nothing),
            },
            "range" | "add" => match (number(), number()) {
                (Some(first), Some(second)) => {
                    let (first, second) = (first.min(last), second.min(last));
                    match command {
                        "range" => SelectionChange::Range(first, second),
                        _ => SelectionChange::AddRange(first, second),
                    }
                }
                _ => return (Outcome::NotSupported, Response::Nothing),
            },
            _ => return (Outcome::NotSupported, Response::Nothing),
        };
        if table.rows == 0 {
            return (Outcome::Done, Response::Nothing);
        }
        (Outcome::Done, self.selection_by_agent(id, change))
    }
}
