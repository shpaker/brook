use gpui::DisplayId;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "macos", target_os = "windows"))]
mod native;

#[cfg(target_os = "linux")]
pub(super) use linux::Tray;
#[cfg(any(target_os = "macos", target_os = "windows"))]
pub(super) use native::Tray;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Anchor {
    /// With a display, coordinates are local logical pixels. Otherwise they are a
    /// screen position reported by the StatusNotifier host.
    pub display: Option<DisplayId>,
    pub x: f32,
    pub y: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Event {
    Toggle(Option<Anchor>),
    Show,
    Add,
    History,
    Reveal(brook::Uuid),
    Settings,
    About,
    Updates,
    Quit,
    Unavailable,
}

pub(super) const MENU: &[(Event, &str)] = &[
    (Event::Show, "Show Brook"),
    (Event::Add, "New Download…"),
    (Event::History, "Show All Downloads"),
    (Event::Settings, "Settings…"),
    (Event::Updates, "Check for Updates…"),
    (Event::About, "About Brook"),
    (Event::Quit, "Quit Brook"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum IconState {
    Idle,
    Active,
    Paused,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Status {
    pub icon: IconState,
    pub text: String,
}

impl Default for Status {
    fn default() -> Self {
        Self {
            icon: IconState::Idle,
            text: "Brook is idle".into(),
        }
    }
}

const ICON_SIZE: u32 = 32;
type IconPoint = (f32, f32);

fn icon_rgba(state: IconState, template: bool) -> Vec<u8> {
    let segments: &[(IconPoint, IconPoint)] = &[
        ((16., 5.), (16., 17.)),
        ((11., 12.), (16., 17.)),
        ((16., 17.), (21., 12.)),
        ((7., 18.), (7., 24.)),
        ((7., 24.), (25., 24.)),
        ((25., 24.), (25., 18.)),
    ];
    let mark_color: [u8; 3] = match state {
        IconState::Idle => [255, 255, 255],
        IconState::Active => [131, 224, 172],
        IconState::Paused => [255, 213, 129],
        IconState::Error => [255, 146, 146],
    };
    let ink = if template { [0, 0, 0] } else { [255, 255, 255] };
    let mark = if template { ink } else { mark_color };

    let mut pixels = Vec::with_capacity((ICON_SIZE * ICON_SIZE * 4) as usize);
    for y in 0..ICON_SIZE {
        for x in 0..ICON_SIZE {
            let mut weight = 0u32;
            let mut rgb = [0u32; 3];
            // Supersample the strokes for menu bars with different scale factors.
            for sy in [0.125, 0.375, 0.625, 0.875] {
                for sx in [0.125, 0.375, 0.625, 0.875] {
                    let (x, y) = (x as f32 + sx, y as f32 + sy);
                    let distance = (x - 25.5).hypot(y - 24.5);
                    let badge = state != IconState::Idle && distance < 6.3;
                    let symbol = match state {
                        IconState::Idle => false,
                        IconState::Active => distance <= 4.2,
                        IconState::Paused => {
                            (21.5..=23.75).contains(&x) || (26.75..=29.).contains(&x)
                        }
                        IconState::Error => (24.3..=26.7).contains(&x) && (y < 25. || y > 26.),
                    } && (20.2..=28.8).contains(&y);
                    let stroke = |&(a, b): &_| segment_distance(x, y, a, b) <= 1.4;
                    let color = if badge && symbol {
                        Some(mark)
                    } else if !badge && segments.iter().any(stroke) {
                        Some(ink)
                    } else if !template && (x - 16.).hypot(y - 16.) <= 15.5 {
                        Some([29, 48, 69])
                    } else {
                        None
                    };
                    if let Some(color) = color {
                        weight += 1;
                        for (sum, sample) in rgb.iter_mut().zip(color) {
                            *sum += u32::from(sample);
                        }
                    }
                }
            }
            pixels.extend(rgb.map(|sum| (sum / weight.max(1)) as u8));
            pixels.push((weight * 255 / 16) as u8);
        }
    }
    pixels
}

fn segment_distance(x: f32, y: f32, (ax, ay): IconPoint, (bx, by): IconPoint) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((x - ax) * dx + (y - ay) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
    (x - (ax + t * dx)).hypot(y - (ay + t * dy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_states_have_distinct_icons() {
        for template in [false, true] {
            let icons = [
                IconState::Idle,
                IconState::Active,
                IconState::Paused,
                IconState::Error,
            ]
            .map(|state| icon_rgba(state, template));
            for (index, icon) in icons.iter().enumerate() {
                assert_eq!(icon.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
                assert!(icon.as_chunks::<4>().0.iter().any(|pixel| pixel[3] == 255));
                assert!(!icons[..index].contains(icon));
            }
        }
    }
}
