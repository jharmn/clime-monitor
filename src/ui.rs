//! Screen layout (128x64):
//!
//! ```text
//! ┌──────────────────────────────┐
//! │greenhouse                  ● │  header: climed device, link indicator
//! │──────────────────────────────│
//! │23.4°C            ▲           │  temperature (inverts while alerting), trend
//! │48.3%             hi 30.0     │  humidity, local thresholds
//! │                  lo  5.0     │  ...or, while alerting, an animated thermometer
//! │updated 12s ago               │  footer: age / link problems / flashing alert banner
//! └──────────────────────────────┘
//! ```
//!
//! The display loop renders at [`FRAME_INTERVAL`]; `tick` counts frames and drives animation.

use std::time::{Duration, Instant};

use embedded_graphics::{
    mono_font::{
        MonoFont, MonoTextStyle, MonoTextStyleBuilder,
        iso_8859_1::{FONT_5X8, FONT_6X10, FONT_9X15, FONT_10X20},
    },
    pixelcolor::BinaryColor,
    prelude::*,
    primitives::{Circle, Line, PrimitiveStyle, Rectangle, RoundedRectangle, Triangle},
    text::{Alignment, Baseline, Text},
};

use crate::{
    display::{Frame, WIDTH},
    state::{Link, Reading, Snapshot, TempAlert},
};

pub const FRAME_INTERVAL: Duration = Duration::from_millis(200);
/// Frames per blink phase (on, then off): ~0.6 s each.
const BLINK: u64 = 3;

const ON: BinaryColor = BinaryColor::On;
const OFF: BinaryColor = BinaryColor::Off;

/// Left edge of the right-hand column (trend, thresholds, alert animation).
const RIGHT_X: i32 = 82;
const TEMP_Y: i32 = 14;
const HUM_Y: i32 = 37;
const FOOTER_Y: i32 = 55;

fn draw(
    f: &mut impl DrawTarget<Color = BinaryColor, Error = core::convert::Infallible>,
    d: impl Drawable<Color = BinaryColor>,
) {
    let Ok(_) = d.draw(f);
}

fn style(font: &'static MonoFont<'static>) -> MonoTextStyle<'static, BinaryColor> {
    MonoTextStyle::new(font, ON)
}

fn inverted(font: &'static MonoFont<'static>) -> MonoTextStyle<'static, BinaryColor> {
    MonoTextStyleBuilder::new()
        .font(font)
        .text_color(OFF)
        .background_color(ON)
        .build()
}

fn text(f: &mut Frame, s: &str, x: i32, y: i32, style: MonoTextStyle<'static, BinaryColor>) {
    draw(f, Text::with_baseline(s, Point::new(x, y), style, Baseline::Top));
}

pub fn render(s: &Snapshot, now: Instant, tick: u64, stale_after: Duration) -> Frame {
    let mut f = Frame::default();
    let alert = s.alert();
    let blink_on = (tick / BLINK).is_multiple_of(2);

    header(&mut f, s, tick);

    // Temperature: inverted on alternate blink phases while alerting.
    let temp = match s.reading {
        Some(r) => format!("{:.1}{}", s.units.convert(r.temperature_c), s.units.symbol()),
        None => format!("--.-{}", s.units.symbol()),
    };
    let temp_style = if alert.is_some() && blink_on {
        inverted(&FONT_10X20)
    } else {
        style(&FONT_10X20)
    };
    text(&mut f, &temp, 0, TEMP_Y, temp_style);

    let hum = match s.reading {
        Some(Reading {
            humidity_pct: Some(h), ..
        }) => format!("{h:.1}%"),
        // climed has a BMP280: there is no humidity to show.
        Some(_) => "RH n/a".into(),
        None => "--.-%".into(),
    };
    text(&mut f, &hum, 0, HUM_Y, style(&FONT_9X15));

    match alert {
        Some(a) => thermometer(&mut f, a, tick),
        None => {
            trend(&mut f, s);
            thresholds(&mut f, s);
        }
    }

    footer(&mut f, s, alert, now, blink_on, stale_after);
    f
}

fn header(f: &mut Frame, s: &Snapshot, tick: u64) {
    let name: String = s.source.chars().take(18).collect();
    text(f, &name, 0, 0, style(&FONT_6X10));
    draw(
        f,
        Line::new(Point::new(0, 11), Point::new(WIDTH as i32 - 1, 11)).into_styled(PrimitiveStyle::with_stroke(ON, 1)),
    );

    // Link indicator, top right: solid dot when connected, blinking ring while connecting, a
    // cross when the broker is unreachable.
    let dot = Circle::new(Point::new(119, 1), 8);
    match s.link {
        Link::Connected => draw(f, dot.into_styled(PrimitiveStyle::with_fill(ON))),
        Link::Connecting => {
            if (tick / BLINK).is_multiple_of(2) {
                draw(f, dot.into_styled(PrimitiveStyle::with_stroke(ON, 1)));
            }
        }
        Link::Down => {
            let stroke = PrimitiveStyle::with_stroke(ON, 1);
            draw(f, Line::new(Point::new(119, 1), Point::new(126, 8)).into_styled(stroke));
            draw(f, Line::new(Point::new(126, 1), Point::new(119, 8)).into_styled(stroke));
        }
    }
}

/// Rising/falling/steady arrow comparing the last two readings.
fn trend(f: &mut Frame, s: &Snapshot) {
    let (Some(r), Some(prev)) = (s.reading, s.previous_temp_c) else {
        return;
    };
    let delta = r.temperature_c - prev;
    let x = RIGHT_X + 4;
    let fill = PrimitiveStyle::with_fill(ON);
    if delta >= 0.1 {
        draw(
            f,
            Triangle::new(Point::new(x, 28), Point::new(x + 10, 28), Point::new(x + 5, 18)).into_styled(fill),
        );
    } else if delta <= -0.1 {
        draw(
            f,
            Triangle::new(Point::new(x, 18), Point::new(x + 10, 18), Point::new(x + 5, 28)).into_styled(fill),
        );
    } else {
        draw(f, Rectangle::new(Point::new(x, 22), Size::new(11, 3)).into_styled(fill));
    }
}

fn thresholds(f: &mut Frame, s: &Snapshot) {
    let small = style(&FONT_5X8);
    if let Some(hi) = s.thresholds.temp_max_c.map(|c| s.units.convert(c)) {
        text(f, &format!("hi{hi:>5.1}"), RIGHT_X + 4, HUM_Y, small);
    }
    if let Some(lo) = s.thresholds.temp_min_c.map(|c| s.units.convert(c)) {
        text(f, &format!("lo{lo:>5.1}"), RIGHT_X + 4, HUM_Y + 9, small);
    }
}

/// The alert animation: a thermometer whose mercury surges up (too hot) or drains away (too
/// cold), next to chevrons scrolling in the same direction.
fn thermometer(f: &mut Frame, alert: TempAlert, tick: u64) {
    // Tube y 14..=44 with the bulb below it (y 39..=53), clear of the footer banner.
    const TUBE_TOP: i32 = 14;
    const TUBE_BOTTOM: i32 = 40;
    const TUBE_X: i32 = RIGHT_X + 6;
    const STEPS: u64 = 10;

    let stroke = PrimitiveStyle::with_stroke(ON, 1);
    let fill = PrimitiveStyle::with_fill(ON);

    draw(
        f,
        RoundedRectangle::with_equal_corners(
            Rectangle::new(
                Point::new(TUBE_X, TUBE_TOP),
                Size::new(9, (TUBE_BOTTOM - TUBE_TOP + 4) as u32),
            ),
            Size::new(4, 4),
        )
        .into_styled(stroke),
    );
    draw(
        f,
        Circle::new(Point::new(TUBE_X - 3, TUBE_BOTTOM - 1), 15).into_styled(fill),
    );

    // Mercury level, 0.0..=1.0 of the tube, sweeping over STEPS frames then holding briefly.
    let phase = (tick % (STEPS + 3)).min(STEPS) as f32 / STEPS as f32;
    let level = match alert {
        TempAlert::High => 0.45 + 0.55 * phase,
        TempAlert::Low => 0.45 * (1.0 - phase),
    };
    let tube_len = (TUBE_BOTTOM - TUBE_TOP - 2) as f32;
    let height = (tube_len * level).round() as i32;
    if height > 0 {
        draw(
            f,
            Rectangle::new(
                Point::new(TUBE_X + 2, TUBE_BOTTOM - height),
                Size::new(5, height as u32 + 1),
            )
            .into_styled(fill),
        );
    }

    // Chevrons, clipped to their column and scrolling 2 px per frame.
    let area = Rectangle::new(Point::new(RIGHT_X + 22, 13), Size::new(22, 41));
    let mut clipped = f.clipped(&area);
    let spacing = 10;
    let offset = ((tick * 2) % spacing as u64) as i32;
    let thick = PrimitiveStyle::with_stroke(ON, 2);
    let left = area.top_left.x + 3;
    let mid = left + 8;
    let right = left + 16;
    for i in -1..=area.size.height as i32 / spacing + 1 {
        match alert {
            TempAlert::High => {
                let y = area.top_left.y + i * spacing - offset + 6;
                draw(
                    &mut clipped,
                    Line::new(Point::new(left, y + 5), Point::new(mid, y)).into_styled(thick),
                );
                draw(
                    &mut clipped,
                    Line::new(Point::new(mid, y), Point::new(right, y + 5)).into_styled(thick),
                );
            }
            TempAlert::Low => {
                let y = area.top_left.y + i * spacing + offset;
                draw(
                    &mut clipped,
                    Line::new(Point::new(left, y), Point::new(mid, y + 5)).into_styled(thick),
                );
                draw(
                    &mut clipped,
                    Line::new(Point::new(mid, y + 5), Point::new(right, y)).into_styled(thick),
                );
            }
        }
    }
}

fn footer(f: &mut Frame, s: &Snapshot, alert: Option<TempAlert>, now: Instant, blink_on: bool, stale_after: Duration) {
    let age = s.reading.map(|r| now.saturating_duration_since(r.received));

    if let Some(a) = alert {
        let (label, op) = match a {
            TempAlert::High => ("TOO HOT", ">"),
            TempAlert::Low => ("TOO COLD", "<"),
        };
        // Quote the limit that actually triggered: ours, or climed's (marked as such).
        let limit = s.alert_limit().map(|(c, from_climed)| {
            let source = if from_climed { " climed" } else { "" };
            format!(" {op}{:.1}{}{source}", s.units.convert(c), s.units.symbol())
        });
        let msg = format!("{label}{}", limit.unwrap_or_default());
        // A full-width banner that flashes between inverted and normal.
        let banner = Rectangle::new(Point::new(0, FOOTER_Y), Size::new(WIDTH, 9));
        let style = if blink_on {
            draw(f, banner.into_styled(PrimitiveStyle::with_fill(ON)));
            MonoTextStyleBuilder::new().font(&FONT_5X8).text_color(OFF).build()
        } else {
            style(&FONT_5X8)
        };
        draw(
            f,
            Text::with_text_style(
                &msg,
                Point::new(WIDTH as i32 / 2, FOOTER_Y + 1),
                style,
                embedded_graphics::text::TextStyleBuilder::new()
                    .alignment(Alignment::Center)
                    .baseline(Baseline::Top)
                    .build(),
            ),
        );
        return;
    }

    let msg = match (s.link, s.source_online, age) {
        (Link::Down, ..) => "broker unreachable".to_owned(),
        (Link::Connecting, _, None) => "connecting...".to_owned(),
        (_, Some(false), _) => "sensor offline".to_owned(),
        (_, _, None) => "waiting for data".to_owned(),
        (_, _, Some(age)) if age >= stale_after => format!("STALE: {} ago", human(age)),
        (_, _, Some(age)) => format!("updated {} ago", human(age)),
    };
    text(f, &msg, 0, FOOTER_Y + 1, style(&FONT_5X8));
}

fn human(d: Duration) -> String {
    let s = d.as_secs();
    match s {
        0..60 => format!("{s}s"),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::{config::Thresholds, state::Message};

    fn snapshot(temp: f64) -> Snapshot {
        let mut s = Snapshot::new(
            "greenhouse".into(),
            Thresholds {
                temp_max_c: Some(30.0),
                temp_min_c: Some(5.0),
                hysteresis_c: 0.5,
                ..Thresholds::default()
            },
        );
        s.set_link(Link::Connected);
        s.apply(
            Message::Telemetry {
                temperature_c: temp,
                humidity_pct: Some(48.3),
            },
            Instant::now(),
        );
        s
    }

    #[test]
    fn human_durations() {
        assert_eq!(human(Duration::from_secs(12)), "12s");
        assert_eq!(human(Duration::from_secs(420)), "7m");
        assert_eq!(human(Duration::from_secs(7200)), "2h");
    }

    #[test]
    fn steady_state_is_static() {
        let s = snapshot(21.4);
        let now = Instant::now();
        let a = render(&s, now, 0, Duration::from_secs(300));
        let b = render(&s, now, 7, Duration::from_secs(300));
        assert!(a == b, "no animation without an alert");
        assert!(a.lit() > 0);
    }

    #[test]
    fn alert_animates() {
        for temp in [31.0, 2.0] {
            let s = snapshot(temp);
            assert!(s.alert().is_some());
            let now = Instant::now();
            let frames: Vec<Frame> = (0..8).map(|t| render(&s, now, t, Duration::from_secs(300))).collect();
            assert!(
                frames.windows(2).all(|w| w[0] != w[1]),
                "every frame should differ at {temp}"
            );
        }
    }

    #[test]
    fn missing_humidity_renders_and_differs() {
        let mut s = snapshot(21.0);
        let now = Instant::now();
        let with = render(&s, now, 0, Duration::from_secs(300));
        s.reading.as_mut().unwrap().humidity_pct = None;
        assert!(render(&s, now, 0, Duration::from_secs(300)) != with);
    }

    #[test]
    fn stale_reading_is_flagged() {
        let mut s = snapshot(21.0);
        let now = Instant::now();
        s.reading = Some(Reading {
            received: now.checked_sub(Duration::from_secs(600)).unwrap_or(now),
            ..s.reading.unwrap()
        });
        let fresh = render(&snapshot(21.0), now, 0, Duration::from_secs(300));
        assert!(render(&s, now, 0, Duration::from_secs(300)) != fresh);
    }
}
