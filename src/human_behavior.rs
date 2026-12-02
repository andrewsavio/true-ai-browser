//! Deterministic input fixtures for UI and accessibility integration tests.

use std::time::Duration;

use crate::{BrowserError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    PointerMove(Point),
    KeyDown(char),
    KeyUp(char),
    Scroll { dx: i32, dy: i32 },
    TouchStart(Point),
    TouchMove(Point),
    TouchEnd(Point),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimedEvent {
    pub offset: Duration,
    pub event: InputEvent,
}

pub fn pointer_path(
    from: Point,
    to: Point,
    steps: u32,
    interval: Duration,
) -> Result<Vec<TimedEvent>> {
    path(from, to, steps, interval, |point, _| {
        InputEvent::PointerMove(point)
    })
}

pub fn touch_drag(
    from: Point,
    to: Point,
    steps: u32,
    interval: Duration,
) -> Result<Vec<TimedEvent>> {
    path(from, to, steps, interval, |point, index| match index {
        0 => InputEvent::TouchStart(point),
        index if index == steps => InputEvent::TouchEnd(point),
        _ => InputEvent::TouchMove(point),
    })
}

fn path(
    from: Point,
    to: Point,
    steps: u32,
    interval: Duration,
    event: impl Fn(Point, u32) -> InputEvent,
) -> Result<Vec<TimedEvent>> {
    validate_schedule(steps, interval)?;
    let component = |start: i32, end: i32, index| {
        (i64::from(start)
            + (i64::from(end) - i64::from(start)) * i64::from(index) / i64::from(steps))
            as i32
    };
    Ok((0..=steps)
        .map(|index| {
            let point = Point {
                x: component(from.x, to.x, index),
                y: component(from.y, to.y, index),
            };
            TimedEvent {
                offset: interval * index,
                event: event(point, index),
            }
        })
        .collect())
}

pub fn keyboard(text: &str, key_interval: Duration, key_hold: Duration) -> Result<Vec<TimedEvent>> {
    let keys = text.chars().count();
    if keys == 0 {
        return Ok(Vec::new());
    }
    let count = u32::try_from(keys).map_err(|_| BrowserError::invalid_input("too many keys"))?;
    validate_schedule(count, key_interval)?;
    if key_hold.is_zero() || key_hold >= key_interval {
        return Err(BrowserError::invalid_input(
            "key hold must be positive and shorter than the key interval",
        ));
    }
    Ok(text
        .chars()
        .enumerate()
        .flat_map(|(index, key)| {
            let offset = key_interval * index as u32;
            [
                TimedEvent {
                    offset,
                    event: InputEvent::KeyDown(key),
                },
                TimedEvent {
                    offset: offset + key_hold,
                    event: InputEvent::KeyUp(key),
                },
            ]
        })
        .collect())
}

pub fn scroll(delta: Point, steps: u32, interval: Duration) -> Result<Vec<TimedEvent>> {
    validate_schedule(steps, interval)?;
    let delta_at =
        |total: i32, step| (i64::from(total) * i64::from(step) / i64::from(steps)) as i32;
    Ok((1..=steps)
        .map(|step| TimedEvent {
            offset: interval * step,
            event: InputEvent::Scroll {
                dx: delta_at(delta.x, step) - delta_at(delta.x, step - 1),
                dy: delta_at(delta.y, step) - delta_at(delta.y, step - 1),
            },
        })
        .collect())
}

fn validate_schedule(steps: u32, interval: Duration) -> Result<()> {
    if !(1..=10_000).contains(&steps) || interval.is_zero() || interval.checked_mul(steps).is_none()
    {
        return Err(BrowserError::invalid_input(
            "expected 1–10,000 input steps and a positive interval within duration bounds",
        ));
    }
    Ok(())
}
