//! What the device tree says about a built-in panel, for every display engine that drives one
//! (#222, #226): the panel an encoder or DSI host drives, the timing in its `panel-timing`
//! child, and the DSI lanes the board wired.

use crate::device_tree::{self, Tree};

const DEFAULT_DSI_LANES: u32 = 4;

/// The timing a panel node's `panel-timing` child gives.
pub fn panel_timing(tree: &dyn Tree, panel: usize) -> Option<crate::edid::Timing> {
    let node = tree.child(panel, b"panel-timing")?;
    let value = |name: &[u8]| {
        tree.property(node, name)
            .and_then(|bytes| device_tree::cell(bytes, 0))
    };
    let (h_front, h_back, h_sync) = (
        value(b"hfront-porch")?,
        value(b"hback-porch")?,
        value(b"hsync-len")?,
    );
    let (v_front, v_back, v_sync) = (
        value(b"vfront-porch")?,
        value(b"vback-porch")?,
        value(b"vsync-len")?,
    );
    Some(crate::edid::Timing {
        clock_khz: value(b"clock-frequency")? / 1000,
        width: value(b"hactive")?,
        height: value(b"vactive")?,
        horizontal_blank: h_front + h_sync + h_back,
        vertical_blank: v_front + v_sync + v_back,
        horizontal_sync_offset: h_front,
        horizontal_sync_width: h_sync,
        vertical_sync_offset: v_front,
        vertical_sync_width: v_sync,
        horizontal_sync_positive: value(b"hsync-active") == Some(1),
        vertical_sync_positive: value(b"vsync-active") == Some(1),
    })
}

/// The panel an encoder drives: its `aux-bus` panel, its child panel, or the node at the far
/// end of its output port's endpoint.
pub fn panel_of(tree: &dyn Tree, encoder: usize) -> Option<usize> {
    if let Some(panel) = tree
        .child(encoder, b"aux-bus")
        .and_then(|bus| tree.child(bus, b"panel"))
    {
        return Some(panel);
    }
    if let Some(panel) = tree.child(encoder, b"panel") {
        return Some(panel);
    }
    let ports = tree.child(encoder, b"ports")?;
    let endpoint = tree
        .child(ports, b"port@1")
        .and_then(|port| tree.child(port, b"endpoint"))?;
    let mut node = device_tree::follow(tree, endpoint, b"remote-endpoint")?;
    for _ in 0..4 {
        node = tree.parent(node)?;
        if tree.property(node, b"compatible").is_some() {
            return Some(node);
        }
    }
    None
}

/// The DSI lanes the board wired to the panel of DSI host `host`: the `data-lanes` of the
/// host's output endpoint, four when it names none.
pub fn dsi_lanes(tree: &dyn Tree, host: usize) -> u32 {
    tree.child(host, b"ports")
        .and_then(|ports| tree.child(ports, b"port@1"))
        .and_then(|port| tree.child(port, b"endpoint"))
        .and_then(|endpoint| tree.property(endpoint, b"data-lanes"))
        .map_or(DEFAULT_DSI_LANES, |lanes| (lanes.len() / 4) as u32)
        .clamp(1, 4)
}
