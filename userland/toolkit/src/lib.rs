//! EggOS's native GUI toolkit (D132, docs/ux/toolkit-v0.3.md): a retained tree of widgets with
//! layout, labels, push buttons, checkboxes, radio buttons, card pickers, lists, text fields and
//! scroll views, focus and keyboard navigation, hover and pressed states, the design's tokens,
//! damage tracking and scale 1x or 2x, drawn in Egg Sans 16 into a window of the window server
//! (`/dev/window`, docs/windows.md). A program that draws its content itself (Files) uses the
//! same pieces through a view: the canvas, the widgets' painting and text editing, context
//! menus and dialog panels. The widgets live in a fixed array and nothing allocates, so
//! a program pays only for the window it shows; a program links the toolkit as a library. The
//! tree renders into any pixel buffer, so host tests compare whole frames.

#![cfg_attr(not(test), no_std)]

#[cfg(eggos_user)]
pub mod application;
pub mod boxes;
pub mod canvas;
pub mod cell_store;
pub mod colour;
pub mod damage;
pub mod drag;
#[cfg(eggos_user)]
pub mod focus_report;
pub mod geometry;
pub mod input;
pub mod menu;
pub mod outline;
pub mod panel;
pub mod screen_names;
pub mod table;
pub mod text;
pub mod text_area;
pub mod text_keys;
pub mod theme;
pub mod tooltip;
pub mod tree;
pub mod undo;
pub mod widget;
#[cfg(eggos_user)]
pub mod window;

pub use eggos_element_tree as elements;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_dead_keys;
#[cfg(test)]
mod tests_slice_two;
