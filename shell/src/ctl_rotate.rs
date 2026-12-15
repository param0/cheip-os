//! Auto-rotate: the accelerometer (Kionix KX022 on the Lumia 735, through
//! IIO) says how the phone is held, the backend turns the screen and the
//! interface turns into place with an animation.
//!
//! Apps, the home and the shade turn; the lock screen stays upright.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use crate::controller::{remember, shared, ui_handle};
use crate::{AppWindow, Shell, Sys};
use slint::ComponentHandle;

/// Wanted rotation from the sensor, degrees (0, 90, 270)
static WANTED: AtomicU32 = AtomicU32::new(0);
/// Raw phone orientation from accelerometer (0, 90, 180, 270) — always updated for camera
static SENSOR_DEG: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicBool = AtomicBool::new(false);
static SCREEN_ON: AtomicBool = AtomicBool::new(true);
/// Proximity sensor state (true = near ear) from iio-sensor-proxy
static PROX_NEAR: AtomicBool = AtomicBool::new(false);
static PROX_BLANKED: AtomicBool = AtomicBool::new(false);
static MONITOR_STARTED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static NOW: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    static TIMER: std::cell::RefCell<Option<slint::Timer>> = const { std::cell::RefCell::new(None) };
}

fn accel_dir() -> Option<std::path::PathBuf> {
    std::fs::read_dir("/sys/bus/iio/devices").ok()?.flatten().map(|e| e.path()).find(|p| p.join("in_accel_x_raw").exists())
}

fn read(dir: &std::path::Path, axis: &str) -> Option<f32> {
    std::fs::read_to_string(dir.join(format!("in_accel_{axis}_raw"))).ok()?.trim().parse().ok()
}

/// "a, b, c; d, e, f; g, h, i" from in_mount_matrix (identity when missing)
fn mount_matrix(dir: &std::path::Path) -> [[f32; 3]; 3] {
    let id = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    let Ok(t) = std::fs::read_to_string(dir.join("in_mount_matrix")) else { return id };
    let v: Vec<f32> = t.split(|c| c == ',' || c == ';').filter_map(|x| x.trim().parse().ok()).collect();
    if v.len() != 9 {
        return id;
    }
    [[v[0], v[1], v[2]], [v[3], v[4], v[5]], [v[6], v[7], v[8]]]
}

/// How the phone is held, from one reading: None when flat or unsure
fn orientation(x: f32, y: f32, z: f32) -> Option<u32> {
    let (ax, ay) = (x.abs(), y.abs());
    // flat on the table: nothing to decide
    if ax.max(ay) < z.abs() * 0.55 {
        return None;
    }
    if ax > ay * 1.6 {
        // left and right were swapped on the Lumia 735: x > 0 is the top to the left
        return Some(if x > 0.0 { 270 } else { 90 });
    }
    if ay > ax * 1.6 {
        // upside down stays upright, like Android
        return Some(0);
    }
    None
}

/// Background listener for iio-sensor-proxy (`monitor-sensor`), providing both
/// Qualcomm SSC accelerometer orientation and call ear-proximity detection.
fn start_iio_proxy_monitor() {
    if cfg!(target_arch = "wasm32") || MONITOR_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        use std::io::{BufRead, BufReader};
        use std::process::{Command, Stdio};
        loop {
            let child = Command::new("stdbuf")
                .args(["-oL", "monitor-sensor", "--accel", "--proximity"])
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .spawn()
                .or_else(|_| {
                    Command::new("monitor-sensor")
                        .args(["--accel", "--proximity"])
                        .stdout(Stdio::piped())
                        .stderr(Stdio::null())
                        .spawn()
                });
            let Ok(mut child) = child else {
                std::thread::sleep(std::time::Duration::from_secs(5));
                continue;
            };
            let apply_ori = |ori: &str| {
                match ori {
                    "left-up" => {
                        SENSOR_DEG.store(90, Ordering::Relaxed);
                        WANTED.store(270, Ordering::Relaxed);
                    }
                    "right-up" => {
                        SENSOR_DEG.store(270, Ordering::Relaxed);
                        WANTED.store(90, Ordering::Relaxed);
                    }
                    "bottom-up" => {
                        SENSOR_DEG.store(180, Ordering::Relaxed);
                        WANTED.store(0, Ordering::Relaxed);
                    }
                    "normal" => {
                        SENSOR_DEG.store(0, Ordering::Relaxed);
                        WANTED.store(0, Ordering::Relaxed);
                    }
                    _ => {}
                }
            };
            if let Some(out) = child.stdout.take() {
                let reader = BufReader::new(out);
                for line in reader.lines().flatten() {
                    let l = line.trim();
                    if let Some(rest) = l.strip_prefix("Accelerometer orientation changed:") {
                        apply_ori(rest.trim());
                    } else if let Some(rest) = l.strip_prefix("=== Has accelerometer (orientation:") {
                        if let Some(ori) = rest.split(',').next() {
                            apply_ori(ori.trim());
                        }
                    } else if let Some(rest) = l.strip_prefix("Proximity value changed:") {
                        let v = rest.trim();
                        let near = v == "1" || v.eq_ignore_ascii_case("near") || v.eq_ignore_ascii_case("true");
                        PROX_NEAR.store(near, Ordering::Relaxed);
                    } else if let Some(rest) = l.strip_prefix("Proximity changed:") {
                        let v = rest.trim();
                        let near = v == "1" || v.eq_ignore_ascii_case("near") || v.eq_ignore_ascii_case("true");
                        PROX_NEAR.store(near, Ordering::Relaxed);
                    } else if let Some(rest) = l.strip_prefix("=== Has proximity sensor (near:") {
                        let v = rest.trim().trim_end_matches(')').trim();
                        let near = v == "1" || v.eq_ignore_ascii_case("near") || v.eq_ignore_ascii_case("true");
                        PROX_NEAR.store(near, Ordering::Relaxed);
                    }
                }
            }
            let _ = child.wait();
            std::thread::sleep(std::time::Duration::from_secs(3));
        }
    });
}

/// Sensor thread: reads 5 times a second while auto-rotate is on and the
/// screen is on; falls back to iio-sensor-proxy (`monitor-sensor`) on devices
/// without raw sysfs IIO accel (e.g. Qualcomm SM8650 SSC via hexagonrpcd).
fn start_sensor() {
    // no sensor (and no threads) in the browser demo
    if cfg!(target_arch = "wasm32") {
        return;
    }
    start_iio_proxy_monitor();
    if RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        // Check quickly for sysfs IIO accelerometer; if absent, iio-sensor-proxy handles it
        let mut tries = 0;
        let dir = loop {
            if let Some(d) = accel_dir() {
                break d;
            }
            tries += 1;
            if tries > 3 || !RUNNING.load(Ordering::SeqCst) {
                eprintln!("rotate: no sysfs IIO accel; using iio-sensor-proxy");
                RUNNING.store(false, Ordering::SeqCst);
                return;
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        };
        let m = mount_matrix(&dir);
        eprintln!("rotate: accelerometer at {}, mount {:?}", dir.display(), m);
        let (mut last, mut same) = (None, 0);
        let mut logged = 0;
        while RUNNING.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(200));
            if !SCREEN_ON.load(Ordering::Relaxed) {
                continue;
            }
            let (Some(rx), Some(ry), Some(rz)) = (read(&dir, "x"), read(&dir, "y"), read(&dir, "z")) else { continue };
            // the chip sits turned on the board: the device tree's mount
            // matrix brings its axes to the phone's
            let x = m[0][0] * rx + m[0][1] * ry + m[0][2] * rz;
            let y = m[1][0] * rx + m[1][1] * ry + m[1][2] * rz;
            let z = m[2][0] * rx + m[2][1] * ry + m[2][2] * rz;
            let o = orientation(x, y, z);
            if logged < 5 && o.is_some() && o != last {
                eprintln!("rotate: x {x} y {y} z {z} -> {o:?}");
                logged += 1;
            }
            if o.is_some() && o == last {
                same += 1;
            } else {
                same = 0;
            }
            last = o;
            if let (Some(o), true) = (o, same >= 2) {
                WANTED.store(o, Ordering::Relaxed);
            }
        }
    });
}

fn stop_sensor() {
    RUNNING.store(false, Ordering::SeqCst);
    WANTED.store(0, Ordering::Relaxed);
}

/// Turn the screen to `deg` with the animation
fn turn(ui: &AppWindow, deg: u32) {
    let from = NOW.with(|n| n.replace(deg));
    if from == deg {
        return;
    }
    let mut delta = deg as i32 - from as i32;
    if delta > 180 {
        delta -= 360;
    }
    if delta < -180 {
        delta += 360;
    }
    #[cfg(feature = "device")]
    i_slint_backend_linuxkms::set_runtime_rotation(deg);
    let sh = ui.global::<Shell>();
    sh.set_landscape(deg == 90 || deg == 270);
    // the new layout starts turned back to where the old one was, smaller
    // so it fits, then turns into place
    let anim = !ui.global::<crate::Theme>().get_lite();
    if anim {
        // while it turns the interface is drawn once into a layer and only
        // that picture is turned: smooth on a slow GPU
        sh.set_rotating(true);
        sh.set_rot_snap(true);
        sh.set_rot_from(-delta as f32);
        sh.set_rot_scale(if delta.abs() == 90 { 360.0 / 640.0 } else { 1.0 });
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(24), move || {
            if let Some(ui) = w.upgrade() {
                let sh = ui.global::<Shell>();
                sh.set_rot_snap(false);
                sh.set_rot_from(0.0);
                sh.set_rot_scale(1.0);
            }
        });
        let w = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(420), move || {
            if let Some(ui) = w.upgrade() {
                ui.global::<Shell>().set_rotating(false);
            }
        });
    }
    ui.window().request_redraw();
    eprintln!("rotate: screen at {deg}°");
}

/// Everything turns with auto-rotate on: apps, home, shade and the lock
/// screen (tablets live on their side). Detox stays upright
fn allowed(ui: &AppWindow) -> bool {
    let sh = ui.global::<Shell>();
    let in_camera = sh.get_app_open() && sh.get_app_id() == "camera";
    !in_camera && !sh.get_screen_off() && !ui.global::<crate::DetoxG>().get_active()
        && matches!(sh.get_screen(), crate::ScreenId::Home | crate::ScreenId::Lock | crate::ScreenId::Switcher)
}

/// Turned by hand (the viewers' rotate button): wins over the sensor until
/// toggled back by hand. u32::MAX = not set.
/// Persists across screen lock/unlock so locking the phone never resets rotation!
static MANUAL: AtomicU32 = AtomicU32::new(u32::MAX);

/// Current display rotation angle in degrees (0, 90, 180, 270)
/// Full 4-way phone orientation from accelerometer (0, 90, 180, 270) for camera photo rotation
pub fn sensor_deg() -> u32 {
    SENSOR_DEG.load(Ordering::Relaxed)
}

pub fn current_deg() -> u32 {
    NOW.with(|n| n.get())
}

pub fn current() -> u32 {
    current_deg()
}

pub fn roll_deg() -> Option<f32> {
    None
}

/// Called often on the UI thread: follow the sensor when allowed + ear-proximity blanking on calls
fn tick() {
    let Some(ui) = ui_handle() else { return };
    // Ear-proximity screen blanking during active non-speaker calls
    let in_ear_call = shared()
        .and_then(|st| st.try_borrow().ok().map(|s| s.call.is_some()))
        .unwrap_or(false)
        && !ui.global::<crate::Phone>().get_call_speaker();
    let prox_near = PROX_NEAR.load(Ordering::Relaxed);
    if in_ear_call && prox_near {
        if !PROX_BLANKED.swap(true, Ordering::Relaxed) && !ui.global::<Shell>().get_screen_off() {
            if let Some(st) = shared() {
                if let Ok(mut s) = st.try_borrow_mut() {
                    s.screen_off = true;
                }
            }
            ui.global::<Shell>().set_screen_off(true);
            crate::system::set_screen(false);
        }
    } else if PROX_BLANKED.swap(false, Ordering::Relaxed) {
        if let Some(st) = shared() {
            if let Ok(mut s) = st.try_borrow_mut() {
                s.screen_off = false;
            }
        }
        ui.global::<Shell>().set_screen_off(false);
        crate::system::set_screen(true);
    }

    let on = ui.global::<Sys>().get_auto_rotate();
    let screen_off = ui.global::<Shell>().get_screen_off();
    SCREEN_ON.store(!screen_off, Ordering::Relaxed);
    // Keep manual rotation untouched while screen is off / locked
    if screen_off {
        return;
    }
    let detox = ui.global::<crate::DetoxG>().get_active();
    let ok = allowed(&ui);
    let manual = MANUAL.load(Ordering::Relaxed);
    if manual != u32::MAX && detox {
        MANUAL.store(u32::MAX, Ordering::Relaxed);
        if !on {
            TIMER.with(|t| *t.borrow_mut() = None);
        }
    }
    let want = if !ok { 0 } else if manual != u32::MAX { manual } else if on { WANTED.load(Ordering::Relaxed) } else { 0 };
    turn(&ui, want);
}

/// The rotate button: portrait to landscape and back, whatever the sensor says
pub fn rotate_by_hand(ui: &AppWindow) {
    let now = NOW.with(|n| n.get());
    let next = if now == 0 { 90 } else { 0 };
    MANUAL.store(if next == 0 { u32::MAX } else { next }, Ordering::Relaxed);
    turn(ui, next);
    if let Some(st) = shared() {
        if let Ok(s) = st.try_borrow() {
            crate::controller::push_toggles(ui, &s);
        }
    }
    TIMER.with(|t| {
        let mut t = t.borrow_mut();
        if t.is_none() {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(150), tick);
            *t = Some(timer);
        }
    });
}

/// Switch auto-rotate on or off (quick settings tile, Display settings)
pub fn set(ui: &AppWindow, on: bool) {
    ui.global::<Sys>().set_auto_rotate(on);
    remember("autorotate", if on { "1" } else { "0" }.into());
    apply(ui, on);
    if let Some(st) = shared() {
        if let Ok(s) = st.try_borrow() {
            crate::controller::push_toggles(ui, &s);
        }
    }
}

/// At start and on change: monitor runs continuously (for call proximity too),
/// auto-rotate follows WANTED when enabled.
pub fn apply(ui: &AppWindow, on: bool) {
    start_iio_proxy_monitor();
    if on {
        start_sensor();
    } else {
        stop_sensor();
    }
    TIMER.with(|t| {
        let mut t = t.borrow_mut();
        if t.is_none() {
            let timer = slint::Timer::default();
            timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(150), tick);
            *t = Some(timer);
        }
    });
    if !on {
        turn(ui, 0);
    }
}
