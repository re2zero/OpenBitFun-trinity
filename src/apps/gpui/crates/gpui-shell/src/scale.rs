//! X11 scale selection for the GPUI shell.
//!
//! GPUI's X11 backend derives its scale factor from `Xft.dpi` (the font DPI),
//! while GDK - and with it GTK, tao/Tauri and the WebKit view embedded in this
//! window - uses the integer window scale from `GDK_SCALE` or the XSettings
//! `Gdk/WindowScalingFactor`. On a DDE desktop with fractional scaling the two
//! disagree: measured on the dev machine, `Xft.dpi: 144` gives GPUI 1.5 while
//! GDK stays at 1. The GPUI window was then 1.5x larger than the Tauri desktop
//! it replaces, and the webview's DPI bridge scaled the page a second time.
//!
//! The web face reproduces the Tauri desktop, so the shell seeds GPUI's scale
//! with GDK's value before GPUI initializes. An explicit
//! `GPUI_X11_SCALE_FACTOR` from the user always wins.

/// Seed `GPUI_X11_SCALE_FACTOR` with GDK's window scale unless the user set
/// it. Call before the GPUI application starts (and before any worker thread
/// exists, since it mutates the process environment).
#[cfg(all(feature = "webview", target_os = "linux"))]
pub fn seed_gpui_x11_scale() {
    if std::env::var_os("GPUI_X11_SCALE_FACTOR").is_some() {
        return;
    }
    let scale = gdk_window_scale().unwrap_or(1.0);
    tracing::info!("GPUI X11 scale seeded from the GDK window scale: {scale}");
    std::env::set_var("GPUI_X11_SCALE_FACTOR", scale.to_string());
}

/// GDK's window scale: the `GDK_SCALE` override first, then the XSettings
/// `Gdk/WindowScalingFactor`, then GDK's own default of 1.
#[cfg(all(feature = "webview", target_os = "linux"))]
fn gdk_window_scale() -> Option<f32> {
    if let Ok(raw) = std::env::var("GDK_SCALE") {
        if let Ok(scale) = raw.trim().parse::<f32>() {
            if scale.is_finite() && scale >= 1.0 {
                return Some(scale);
            }
        }
    }
    // GDK clamps the XSettings value to at least 1 (and GPUI's parser
    // rejects non-positive scales outright).
    xsettings_window_scale().map(|scale| scale.max(1) as f32)
}

/// Reads `Gdk/WindowScalingFactor` from the XSettings manager of the current
/// display. `None` when there is no XSettings manager, no such setting, or
/// the session is not X11.
#[cfg(all(feature = "webview", target_os = "linux"))]
fn xsettings_window_scale() -> Option<i32> {
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _};

    let (connection, _screen) = x11rb::connect(None).ok()?;
    let intern = |name: &[u8]| {
        connection
            .intern_atom(false, name)
            .ok()?
            .reply()
            .ok()
            .map(|reply| reply.atom)
    };
    let selection = intern(b"_XSETTINGS_S0")?;
    let owner = connection
        .get_selection_owner(selection)
        .ok()?
        .reply()
        .ok()?
        .owner;
    if owner == x11rb::NONE {
        return None;
    }
    let settings = intern(b"_XSETTINGS_SETTINGS")?;
    let reply = connection
        .get_property(false, owner, settings, AtomEnum::ANY, 0, u32::MAX)
        .ok()?
        .reply()
        .ok()?;
    parse_window_scaling(&reply.value)
}

/// Byte order of one XSettings property block.
#[derive(Clone, Copy)]
enum Order {
    Lsb,
    Msb,
}

impl Order {
    fn from_first_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Lsb),
            1 => Some(Self::Msb),
            _ => None,
        }
    }

    fn u16(self, bytes: &[u8]) -> Option<u16> {
        let pair: [u8; 2] = bytes.get(..2)?.try_into().ok()?;
        Some(match self {
            Self::Lsb => u16::from_le_bytes(pair),
            Self::Msb => u16::from_be_bytes(pair),
        })
    }

    fn u32(self, bytes: &[u8]) -> Option<u32> {
        let quad: [u8; 4] = bytes.get(..4)?.try_into().ok()?;
        Some(match self {
            Self::Lsb => u32::from_le_bytes(quad),
            Self::Msb => u32::from_be_bytes(quad),
        })
    }
}

/// Parses one `_XSETTINGS_SETTINGS` value and returns
/// `Gdk/WindowScalingFactor` when present as an integer setting.
///
/// Wire layout (XSettings spec): byte order, 3 padding bytes, serial, setting
/// count, then per setting: type, unused, name length (u16), padded name,
/// serial, value (4 bytes for integers), last-change serial.
fn parse_window_scaling(settings: &[u8]) -> Option<i32> {
    let order = Order::from_first_byte(*settings.first()?)?;
    let mut cursor = 4;
    let read = |cursor: &mut usize, len: usize| {
        let slice = settings.get(*cursor..*cursor + len)?;
        *cursor += len;
        Some(slice)
    };
    order.u32(read(&mut cursor, 4)?)?; // serial
    let count = order.u32(read(&mut cursor, 4)?)?;
    for _ in 0..count {
        let kind = *read(&mut cursor, 1)?.first()?;
        read(&mut cursor, 1)?; // unused
        let name_len = usize::from(order.u16(read(&mut cursor, 2)?)?);
        let name = read(&mut cursor, name_len)?;
        cursor += (4 - name_len % 4) % 4;
        order.u32(read(&mut cursor, 4)?)?; // serial
        match kind {
            // Integer: one i32.
            0 => {
                let value = order.u32(read(&mut cursor, 4)?)? as i32;
                if name == b"Gdk/WindowScalingFactor" {
                    return Some(value);
                }
            }
            // String: length-prefixed, padded bytes.
            1 => {
                let len = order.u32(read(&mut cursor, 4)?)? as usize;
                read(&mut cursor, len)?;
                cursor += (4 - len % 4) % 4;
            }
            // Color: four u16 channels.
            2 => {
                read(&mut cursor, 8)?;
            }
            _ => return None,
        }
        order.u32(read(&mut cursor, 4)?)?; // last-change serial
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One little-endian XSettings block with a single integer setting.
    fn integer_setting(name: &str, value: i32) -> Vec<u8> {
        let mut bytes = vec![0u8]; // LSBFirst
        bytes.extend_from_slice(&[0, 0, 0]); // padding
        bytes.extend_from_slice(&1u32.to_le_bytes()); // serial
        bytes.extend_from_slice(&1u32.to_le_bytes()); // one setting
        bytes.push(0); // Integer
        bytes.push(0);
        bytes.extend_from_slice(&(name.len() as u16).to_le_bytes());
        bytes.extend_from_slice(name.as_bytes());
        bytes.resize(bytes.len() + (4 - name.len() % 4) % 4, 0);
        bytes.extend_from_slice(&1u32.to_le_bytes()); // serial
        bytes.extend_from_slice(&(value as u32).to_le_bytes());
        bytes.extend_from_slice(&2u32.to_le_bytes()); // last change
        bytes
    }

    #[test]
    fn reads_the_scaling_setting() {
        assert_eq!(
            parse_window_scaling(&integer_setting("Gdk/WindowScalingFactor", 2)),
            Some(2)
        );
    }

    #[test]
    fn ignores_other_settings() {
        assert_eq!(
            parse_window_scaling(&integer_setting("Gtk/FontName", 2)),
            None
        );
    }

    #[test]
    fn big_endian_blocks_parse_too() {
        let mut bytes = integer_setting("Gdk/WindowScalingFactor", 2);
        // Rewrite the block as MSBFirst: byte order byte plus every u32/u16.
        bytes[0] = 1;
        for range in [4..8, 8..12] {
            bytes[range].reverse();
        }
        let name_len_at = 14usize;
        bytes[name_len_at..name_len_at + 2].reverse();
        let value_at = name_len_at + 2 + 24 + 4;
        bytes[value_at..value_at + 4].reverse();
        let last_at = value_at + 4;
        bytes[last_at..last_at + 4].reverse();
        assert_eq!(parse_window_scaling(&bytes), Some(2));
    }

    #[test]
    fn malformed_blocks_answer_none() {
        assert_eq!(parse_window_scaling(&[]), None);
        assert_eq!(parse_window_scaling(&[7, 0, 0, 0]), None);
        assert_eq!(parse_window_scaling(&[0, 0, 0, 0]), None);
    }
}
