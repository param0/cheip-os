//! Tasti fisici del telefono (volume e accensione) letti da evdev,
//! in un thread: i Lumia li espongono come gpio-keys o pm8941-pwrkey.

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Key {
    VolumeUp,
    VolumeDown,
    Power,
    PowerLong,
    /// Power and volume down together, or 3-finger swipe down: a screenshot
    Screenshot,
    /// Hardware Home key (KEY_HOME): back to the home screen
    Home,
    /// Hardware Back key (KEY_BACK): one step back, as the back gesture
    Back,
    /// Hardware Menu / recent apps key (KEY_MENU, KEY_APPSELECT): the app
    /// switcher, as the recents button
    Recents,
    /// 3+ fingers on screen: freeze UI touches so multi-finger gestures never click apps underneath
    TouchFreeze(bool),
    /// 2-finger pinch delta for CameraApp zoom
    PinchZoom(f32),
}

/// Power held right now (the keys sit on two input devices: the combo for a
/// screenshot needs both)
static POWER_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static VOLDOWN_DOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The power press under way: its id, bit 31 once it is used (long press or
/// screenshot) so its release is not a short press too
static POWER_HELD: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Seconds since the epoch of the last touch or key (screen timeout)
pub static LAST_ACTIVITY: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Seconds since the shell started, on a monotonic clock: setting the date or
/// time must not look like hours of inactivity and turn the screen off
pub fn mono_secs() -> u64 {
    static START: std::sync::OnceLock<web_time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(web_time::Instant::now).elapsed().as_secs() + 1
}

/// Milliseconds on the same clock (double presses)
pub fn mono_ms() -> u64 {
    static START: std::sync::OnceLock<web_time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(web_time::Instant::now).elapsed().as_millis() as u64 + 1
}

pub fn touch_activity() {
    LAST_ACTIVITY.store(mono_secs(), std::sync::atomic::Ordering::Relaxed);
}

#[cfg(feature = "native")]
pub fn listen<F: Fn(Key) + Send + Sync + Clone + 'static>(on_key: F) {
    use crate::evdev_lite::{enumerate, EV_KEY, KEY_APPSELECT, KEY_BACK, KEY_HOME, KEY_MENU, KEY_POWER, KEY_VOLUMEDOWN, KEY_VOLUMEUP};
    touch_activity();
    for mut dev in enumerate() {
        if !(dev.has_key(KEY_VOLUMEUP) || dev.has_key(KEY_VOLUMEDOWN) || dev.has_key(KEY_POWER) || dev.has_key(KEY_HOME) || dev.has_key(KEY_BACK) || dev.has_key(KEY_MENU) || dev.has_key(KEY_APPSELECT)) {
            // Touchscreen and the rest: note activity + detect 3-finger swipe down + 2-finger pinch!
            let on_key = on_key.clone();
            let _ = std::thread::Builder::new().name("touch-watch".into()).spawn(move || {
                const EV_ABS: u16 = 3;
                const ABS_MT_SLOT: u16 = 0x2f;
                const ABS_MT_POSITION_X: u16 = 0x35;
                const ABS_MT_POSITION_Y: u16 = 0x36;
                const ABS_MT_TRACKING_ID: u16 = 0x39;

                let mut slot: usize = 0;
                let mut active = [false; 10];
                let mut has_x = [false; 10];
                let mut has_y = [false; 10];
                let mut cur_x = [0i32; 10];
                let mut cur_y = [0i32; 10];
                let mut start_x = [0i32; 10];
                let mut start_y = [0i32; 10];
                let mut armed_3 = false;
                let mut pinch_last: f32 = 0.0;
                let mut fired = false;
                let mut last_shot_ms: u64 = 0;

                loop {
                    let Ok(events) = dev.read_events() else { return };
                    touch_activity();
                    for ev in events {
                        if ev.kind != EV_ABS {
                            continue;
                        }
                        match ev.code {
                            ABS_MT_SLOT => {
                                slot = (ev.value as usize).min(9);
                            }
                            ABS_MT_TRACKING_ID => {
                                if ev.value >= 0 {
                                    active[slot] = true;
                                    // Do NOT copy stale cur_x/cur_y from previous touches;
                                    // wait for the fresh ABS_MT_POSITION_X/Y of this finger!
                                    has_x[slot] = false;
                                    has_y[slot] = false;
                                } else {
                                    active[slot] = false;
                                    has_x[slot] = false;
                                    has_y[slot] = false;
                                }
                                let count = active.iter().filter(|&&a| a).count();
                                if count >= 3 && !armed_3 {
                                    armed_3 = true;
                                    fired = false;
                                    on_key(Key::TouchFreeze(true));
                                    for i in 0..10 {
                                        if active[i] && has_x[i] {
                                            start_x[i] = cur_x[i];
                                        }
                                        if active[i] && has_y[i] {
                                            start_y[i] = cur_y[i];
                                        }
                                    }
                                } else if count == 0 && armed_3 {
                                    armed_3 = false;
                                    fired = false;
                                    on_key(Key::TouchFreeze(false));
                                } else if count < 3 && count > 0 && armed_3 {
                                    // Keep touch frozen until all fingers lift so releasing finger #0 never clicks!
                                    fired = true;
                                }
                            }
                            ABS_MT_POSITION_X => {
                                cur_x[slot] = ev.value;
                                if active[slot] && !has_x[slot] {
                                    start_x[slot] = ev.value;
                                    has_x[slot] = true;
                                }
                            }
                            ABS_MT_POSITION_Y => {
                                cur_y[slot] = ev.value;
                                if active[slot] && !has_y[slot] {
                                    start_y[slot] = ev.value;
                                    has_y[slot] = true;
                                }
                            }
                            _ => {}
                        }
                    }
                    if armed_3 && !fired {
                        let now_ms = mono_ms();
                        if now_ms.saturating_sub(last_shot_ms) > 1500 {
                            let mut down_portrait = 0;
                            let mut down_land_a = 0;
                            let mut down_land_b = 0;
                            for i in 0..10 {
                                if active[i] && has_x[i] && has_y[i] {
                                    let dy = cur_y[i] - start_y[i];
                                    let dx = cur_x[i] - start_x[i];
                                    if dy > 140 && dy.abs() > dx.abs() { down_portrait += 1; }
                                    if dx > 140 && dx.abs() > dy.abs() { down_land_a += 1; }
                                    if dx < -140 && dx.abs() > dy.abs() { down_land_b += 1; }
                                }
                            }
                            if down_portrait >= 3 || down_land_a >= 3 || down_land_b >= 3 {
                                fired = true;
                                last_shot_ms = now_ms;
                                on_key(Key::Screenshot);
                            }
                        }
                    }
                    let mut f2_idx = [0usize; 2];
                    let mut f2_cnt = 0usize;
                    for i in 0..10 {
                        if active[i] && has_x[i] && has_y[i] {
                            if f2_cnt < 2 { f2_idx[f2_cnt] = i; }
                            f2_cnt += 1;
                        }
                    }
                    if f2_cnt == 2 {
                        let dx = (cur_x[f2_idx[0]] - cur_x[f2_idx[1]]) as f32;
                        let dy = (cur_y[f2_idx[0]] - cur_y[f2_idx[1]]) as f32;
                        let dist = (dx * dx + dy * dy).sqrt();
                        if pinch_last > 0.0 && dist > 30.0 {
                            let dd = (dist - pinch_last).clamp(-80.0, 80.0);
                            if dd.abs() > 4.0 {
                                on_key(Key::PinchZoom(dd / 260.0));
                                pinch_last = dist;
                            }
                        } else if dist > 30.0 {
                            pinch_last = dist;
                        }
                    } else {
                        pinch_last = 0.0;
                    }
                }
            });
            continue;
        }
        let on_key = on_key.clone();
        // Power: short press on release, long press after 600 ms held
        let held = &POWER_HELD;
        let _ = std::thread::Builder::new().name("keys".into()).spawn(move || loop {
            let Ok(events) = dev.read_events() else { return };
            for ev in events {
                if ev.kind != EV_KEY {
                    continue;
                }
                touch_activity();
                if ev.code == KEY_POWER {
                    use std::sync::atomic::Ordering::SeqCst;
                    if ev.value == 1 {
                        POWER_DOWN.store(true, SeqCst);
                        let id = (held.fetch_add(1, SeqCst) + 1) & 0x7fff_ffff;
                        held.store(id, SeqCst);
                        if VOLDOWN_DOWN.load(SeqCst) {
                            held.store(id | 0x8000_0000, SeqCst);
                            on_key(Key::Screenshot);
                            continue;
                        }
                        let on_key = on_key.clone();
                        std::thread::spawn(move || {
                            std::thread::sleep(std::time::Duration::from_millis(600));
                            // Still the same press and not released: long press
                            if held.compare_exchange(id, id | 0x8000_0000, SeqCst, SeqCst).is_ok() {
                                on_key(Key::PowerLong);
                            }
                        });
                    } else if ev.value == 0 {
                        POWER_DOWN.store(false, SeqCst);
                        let v = held.load(SeqCst);
                        if v & 0x8000_0000 == 0 {
                            // Released before 600 ms: short press. Bump so the timer sees a new id
                            held.store((v + 1) & 0x7fff_ffff, SeqCst);
                            on_key(Key::Power);
                        } else {
                            held.store((v + 1) & 0x7fff_ffff, SeqCst);
                        }
                    }
                    continue;
                }
                if ev.code == KEY_VOLUMEDOWN {
                    use std::sync::atomic::Ordering::SeqCst;
                    VOLDOWN_DOWN.store(ev.value != 0, SeqCst);
                    if ev.value == 1 && POWER_DOWN.load(SeqCst) {
                        // the power press becomes part of the screenshot
                        POWER_HELD.fetch_or(0x8000_0000, SeqCst);
                        on_key(Key::Screenshot);
                        continue;
                    }
                    if ev.value == 2 && POWER_DOWN.load(SeqCst) {
                        continue;
                    }
                }
                // Solo la pressione (1) e la ripetizione (2), non il rilascio
                if ev.value == 0 {
                    continue;
                }
                match ev.code {
                    KEY_VOLUMEUP => on_key(Key::VolumeUp),
                    KEY_VOLUMEDOWN => on_key(Key::VolumeDown),
                    KEY_HOME if ev.value == 1 => on_key(Key::Home),
                    KEY_BACK if ev.value == 1 => on_key(Key::Back),
                    KEY_MENU | KEY_APPSELECT if ev.value == 1 => on_key(Key::Recents),
                    _ => {}
                }
            }
        });
    }
}

#[cfg(not(feature = "native"))]
pub fn listen<F: Fn(Key) + Send + Sync + Clone + 'static>(_on_key: F) {}
