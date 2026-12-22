//! The screens as the window server names them (`GET_SCREEN_NAMES`, #231).

use crate::text::Text;

/// The most screens the window server lists.
pub const MOST_SCREENS: usize = 8;

/// A screen: its name (`Built-in`, `HDMI 1`, ...), its device's size, whether it is the main
/// one and whether it is built in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ScreenName {
    pub name: Text<16>,
    pub width: u32,
    pub height: u32,
    pub main: bool,
    pub built_in: bool,
}
