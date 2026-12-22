//! The icon by the clock: a disc in the colour of how things stand.

use spare_core::engine::Health;

fn colour(h: Health) -> [f32; 3] {
    match h {
        Health::Good => [47., 122., 62.],
        Health::Busy => [91., 58., 158.],
        Health::Notice => [200., 134., 14.],
        Health::Bad => [190., 48., 38.],
    }
}

/// How far `(x, y)` is from the line between two points.
fn from_line(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy).max(1e-6)).clamp(0., 1.);
    (x - a.0 - t * dx).hypot(y - a.1 - t * dy)
}

/// The mark on the disc at unit size: a tick, a tyre or an exclamation
/// mark. Gives the distance outside its strokes.
fn mark(h: Health, x: f32, y: f32) -> f32 {
    match h {
        Health::Good => {
            let bend = (0.44, 0.66);
            from_line(x, y, (0.29, 0.51), bend).min(from_line(x, y, bend, (0.72, 0.35))) - 0.065
        }
        Health::Busy => {
            let d = (x - 0.5).hypot(y - 0.5);
            ((d - 0.25).abs() - 0.06).min(d - 0.08)
        }
        Health::Notice | Health::Bad => (from_line(x, y, (0.5, 0.26), (0.5, 0.54)) - 0.065)
            .min((x - 0.5).hypot(y - 0.73) - 0.07),
    }
}

/// The icon as RGBA.
pub fn icon(h: Health, size: u32) -> Vec<u8> {
    let s = size as f32;
    let c = colour(h);
    let mut out = Vec::with_capacity((size * size * 4) as usize);
    for y in 0..size {
        for x in 0..size {
            let (u, v) = ((x as f32 + 0.5) / s, (y as f32 + 0.5) / s);
            let cover = |d: f32| (0.5 - d * s).clamp(0., 1.);
            let disc = cover((u - 0.5).hypot(v - 0.5) - 0.48);
            let white = cover(mark(h, u, v));
            out.extend(c.map(|k| (k + (255. - k) * white) as u8));
            out.push((disc * 255.) as u8);
        }
    }
    out
}

#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Click {
    Open,
    BackUp,
    Quit,
}

pub use imp::Tray;

#[cfg(windows)]
mod imp {
    use super::*;
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{
        Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    };

    pub struct Tray {
        icon: TrayIcon,
        shown: Option<(Health, String)>,
    }

    impl Tray {
        /// On the window's own thread, whose message loop serves the icon.
        pub fn start(
            main: bool,
            on: impl Fn(Click) + Clone + Send + Sync + 'static,
        ) -> Option<Tray> {
            let open = MenuItem::new("Open Spare", true, None);
            let now = MenuItem::new("Back up now", true, None);
            let quit = MenuItem::new("Quit", true, None);
            let menu = Menu::new();
            menu.append(&open).ok()?;
            if main {
                menu.append(&now).ok()?;
            }
            menu.append_items(&[&PredefinedMenuItem::separator(), &quit])
                .ok()?;
            let ids = [
                (open.id().clone(), Click::Open),
                (now.id().clone(), Click::BackUp),
                (quit.id().clone(), Click::Quit),
            ];
            let f = on.clone();
            MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
                if let Some((_, c)) = ids.iter().find(|(i, _)| *i == e.id) {
                    f(*c);
                }
            }));
            TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
                if let TrayIconEvent::Click {
                    button: MouseButton::Left,
                    button_state: MouseButtonState::Up,
                    ..
                } = e
                {
                    on(Click::Open);
                }
            }));
            let icon = TrayIconBuilder::new()
                .with_menu(Box::new(menu))
                .with_menu_on_left_click(false)
                .with_tooltip("Spare")
                .with_icon(Icon::from_rgba(super::icon(Health::Notice, 32), 32, 32).ok()?)
                .build()
                .ok()?;
            Some(Tray { icon, shown: None })
        }

        pub fn show(&mut self, h: Health, text: &str) {
            let new = (h, text.to_string());
            if self.shown.as_ref() == Some(&new) {
                return;
            }
            if self.shown.as_ref().map(|s| s.0) != Some(h) {
                let _ = self
                    .icon
                    .set_icon(Icon::from_rgba(super::icon(h, 32), 32, 32).ok());
            }
            // Windows keeps 127 characters.
            let tip: String = text.chars().take(127).collect();
            let _ = self.icon.set_tooltip(Some(tip));
            self.shown = Some(new);
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub struct Tray;

    impl Tray {
        pub fn start(_: bool, _: impl Fn(Click) + Clone + Send + Sync + 'static) -> Option<Tray> {
            None
        }

        pub fn show(&mut self, _: Health, _: &str) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icons_have_a_disc_and_a_mark() {
        for h in [Health::Good, Health::Busy, Health::Notice, Health::Bad] {
            let px = icon(h, 32);
            assert_eq!(px.len(), 32 * 32 * 4);
            assert_eq!(px[3], 0, "a clear corner");
            assert!(px.chunks(4).any(|p| p.iter().all(|&v| v > 240)), "{h:?}");
        }
    }
}
