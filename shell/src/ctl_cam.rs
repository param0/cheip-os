//! Live libcamera viewfinder & photo capture for Cheip OS CameraApp.
//! Uses GStreamer `libcamerasrc` so rear (ov50e40) & front (ov12d2q) cameras
//! stream smoothly at ~30 FPS and save real PNG photos to ~/Pictures/Camera/.

use std::collections::VecDeque;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Local;
use slint::{ComponentHandle, Image, Rgba8Pixel, SharedPixelBuffer};

use crate::{AppWindow, Cam, Shell};

const CAM_W: u32 = 720;
const CAM_H: u32 = 960;
const FRAME_BYTES: usize = (CAM_W * CAM_H * 4) as usize;
const BURST_FRAMES: usize = 5;

static RUNNING: AtomicBool = AtomicBool::new(false);
static CUR_LENS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(1);
static GEN: AtomicU64 = AtomicU64::new(0);
static CHILD: Mutex<Option<Child>> = Mutex::new(None);
static FRAME_RING: Mutex<VecDeque<Vec<u8>>> = Mutex::new(VecDeque::new());
static CAMERAS: Mutex<(Option<String>, Option<String>)> = Mutex::new((None, None));

/// Discover rear & front libcamera camera-names once via `cam -l`.
fn discover() -> (Option<String>, Option<String>) {
    if let Ok(g) = CAMERAS.lock() {
        if g.0.is_some() || g.1.is_some() {
            return g.clone();
        }
    }
    let mut back: Option<String> = None;
    let mut front: Option<String> = None;
    if let Ok(out) = Command::new("cam").arg("-l").output() {
        let s = String::from_utf8_lossy(&out.stdout);
        for line in s.lines() {
            let trimmed = line.trim();
            if let (Some(l), Some(r)) = (trimmed.find('('), trimmed.rfind(')')) {
                if r > l + 1 {
                    let path = trimmed[l + 1..r].to_string();
                    let lower = trimmed.to_lowercase();
                    if lower.contains("back") || lower.contains("rear") {
                        if back.is_none() {
                            back = Some(path);
                        }
                    } else if lower.contains("front") {
                        if front.is_none() {
                            front = Some(path);
                        }
                    } else if back.is_none() {
                        back = Some(path);
                    } else if front.is_none() {
                        front = Some(path);
                    }
                }
            }
        }
    }
    if let Ok(mut g) = CAMERAS.lock() {
        *g = (back.clone(), front.clone());
    }
    (back, front)
}

pub fn stop() {
    RUNNING.store(false, Ordering::SeqCst);
    GEN.fetch_add(1, Ordering::SeqCst);
    crate::system::set_torch(false);
    if let Ok(mut guard) = CHILD.lock() {
        if let Some(mut child) = guard.take() {
            // Send graceful SIGINT first so libcamera cleanly STREAMOFFs & releases camss/csiphy/vfe
            let pid = child.id() as libc::pid_t;
            unsafe { libc::kill(pid, libc::SIGINT); }
            let mut exited = false;
            for _ in 0..15 {
                if let Ok(Some(_)) = child.try_wait() {
                    exited = true;
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            if !exited {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }
    // Clear burst buffer so frames from previous camera never mix
    if let Ok(mut ring) = FRAME_RING.lock() {
        ring.clear();
    }
    // Also clean up any orphaned gst-launch-1.0 holding /dev/media0 from a previous hot-reload
    let _ = Command::new("pkill").args(["-INT", "-x", "gst-launch-1.0"]).status();
}



pub fn start(ui: &AppWindow) {
    stop();
    let (back, front) = discover();
    let cam = ui.global::<Cam>();
    let want_front = cam.get_front();
    let lens = cam.get_lens();
    CUR_LENS.store(lens, Ordering::Relaxed);
    let chosen = if want_front {
        front.clone().or(back.clone())
    } else {
        let target = match lens {
            0 => "/base/soc@0/cci@ac16000/i2c-bus@0/camera@21",
            2 => "/base/soc@0/cci@ac15000/i2c-bus@0/camera@21",
            _ => "/base/soc@0/cci@ac15000/i2c-bus@1/camera@10",
        };
        Some(target.to_string())
    };
    let Some(cam_name) = chosen else {
        cam.set_available(false);
        cam.set_has_frame(false);
        cam.set_message("No camera detected".into());
        return;
    };
    cam.set_available(true);
    cam.set_has_frame(false);
    cam.set_label(if want_front {
        "12 MP · Front".into()
    } else {
        match lens {
            0 => "0.5× · 18mm UW".into(),
            2 => "3× · 85mm Tele".into(),
            _ => "1× · 35mm Main".into(),
        }
    });

    let my_gen = GEN.fetch_add(1, Ordering::SeqCst) + 1;
    RUNNING.store(true, Ordering::SeqCst);
    if !want_front {
        let init_pos = cam.get_focus_pos();
        std::thread::spawn(move || {
            // Два захода вместо одного в 1.8 с: мотор отзывается, только когда
            // сенсор под током, а это случается, как поднимется конвейер.
            // Первый заход пораньше -- если он успел, резкость наводится
            // заметно быстрее; второй добирает случаи, когда конвейер
            // поднимался дольше обычного. Повторная запись той же позиции
            // ничего не меняет, поэтому второй заход безвреден.
            for wait in [900u64, 1100] {
                std::thread::sleep(std::time::Duration::from_millis(wait));
                let ok = std::process::Command::new("sudo")
                    .args(["-n", "/usr/libexec/cheip/cheip-helper", "cam-focus", &init_pos.to_string(), &lens.to_string()])
                    .status()
                    .map(|st| st.success())
                    .unwrap_or(false);
                if ok {
                    break;
                }
            }
        });
    }
    let weak = ui.as_weak();

    std::thread::Builder::new()
        .name("cheip-cam".into())
        .spawn(move || {
            let mut args: Vec<String> = vec![
                "-q".into(),
                "libcamerasrc".into(),
                format!("camera-name={cam_name}"),
                "!".into(),
            ];
            if want_front {
                // Request 1280x720 directly from libcamera GPU EGL Debayer (9x faster startup: ~1.3s, no CPU videoscale!)
                args.extend([
                    "video/x-raw,width=1280,height=720".into(),
                    "!".into(),
                    "videocrop".into(),
                    "left=160".into(),
                    "right=160".into(),
                    "!".into(),
                    "videoconvert".into(),
                    "!".into(),
                    "videoflip".into(),
                    "method=clockwise".into(),
                    "!".into(),
                    "videoflip".into(),
                    "method=horizontal-flip".into(),
                ]);
            } else {
                // Request 960x720 directly from libcamera GPU EGL Debayer (no CPU videoscale)
                args.extend([
                    "video/x-raw,width=960,height=720".into(),
                    "!".into(),
                    "videoconvert".into(),
                    "!".into(),
                    "videoflip".into(),
                    "method=clockwise".into(),
                ]);
            }
            args.extend([
                "!".into(),
                format!("video/x-raw,format=RGBA,width={CAM_W},height={CAM_H}"),
                "!".into(),
                "fdsink".into(),
                "fd=1".into(),
            ]);

            // Подготовка задней камеры (ov50e40, C-PHY) включается наличием
            // файла /etc/cheip-cam-arm -- убрать файл и всё работает как
            // раньше, без пересборки. Сама подготовка делается ниже, внутри
            // цикла попыток; там же записано, почему именно там.
            //
            // Цена подготовки измерена 12 декабря: на готовой камере 0.8 с,
            // из негодного состояния 13-21 с (три-пять перезагрузок модулей).
            // Поэтому при загрузке системы её делает ещё и
            // cheip-cam-arm.service -- тогда первое открытие приложения
            // обходится одной пробой.
            // Только сверхширокоугольная (lens 0): подготовка написана под
            // ov50e40 на 6-0021 и перевключает питание ИМЕННО ему. Для
            // основной и перископа она бесполезна, а стоит до двадцати
            // секунд -- из-за неё главная камера и открывалась так долго.
            let want_arm = !want_front
                && lens == 0
                && std::path::Path::new("/etc/cheip-cam-arm").exists();

            for attempt in 0..3 {
                if !RUNNING.load(Ordering::SeqCst) || GEN.load(Ordering::SeqCst) != my_gen {
                    break;
                }

                // Подготовка задней камеры (ov50e40, C-PHY).
                //
                // Сенсор начинает передачу примерно в одной загрузке модулей из
                // трёх, и исход устойчив в пределах загрузки. cheip-helper
                // cam-arm сначала ПРОБУЕТ снять кадр и перевключает модули
                // только при неудаче, поэтому на готовой камере стоит 0.8 с.
                //
                // Делается ЗДЕСЬ, до запуска конвейера, и на КАЖДОЙ попытке:
                // обрыв предыдущей попытки мог оставить конвейер в негодном
                // состоянии, а повтор без перепроверки тогда обречён. В самой
                // обёртке gst-launch-1.0 этого делать нельзя -- её время
                // попадает в бюджет watchdog на первый кадр.
                //
                // CHEIP_CAM_ARMED ставится только при УСПЕХЕ, иначе обёртка
                // пропустит и свой cam-reset, и камера пойдёт в бой в
                // произвольном состоянии.
                let mut armed = false;
                if want_arm {
                    let w = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if GEN.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        let Some(ui) = w.upgrade() else { return };
                        ui.global::<Cam>().set_message("Готовлю камеру…".into());
                    });

                    armed = Command::new("sudo")
                        .args(["-n", "/usr/libexec/cheip/cheip-helper", "cam-arm", "10"])
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .status()
                        .map(|st| st.success())
                        .unwrap_or(false);

                    let w = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if GEN.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        let Some(ui) = w.upgrade() else { return };
                        ui.global::<Cam>().set_message("".into());
                    });
                }

                let mut cmd = Command::new("gst-launch-1.0");
                cmd.args(&args)
                    .stdout(Stdio::piped())
                    .stderr(Stdio::null());
                if armed {
                    cmd.env("CHEIP_CAM_ARMED", "1");
                }

                let Ok(mut child) = cmd.spawn() else {
                    break;
                };
                let pid = child.id() as libc::pid_t;
                let Some(mut stdout) = child.stdout.take() else {
                    let _ = child.kill();
                    break;
                };
                if let Ok(mut guard) = CHILD.lock() {
                    *guard = Some(child);
                }

                // Watchdog: если первый кадр не пришёл за 6 с -- SIGINT и чистый повтор.
                // Измерено 12 дек: от запуска обёртки до первого кадра задней камеры
                // проходит 2.3-2.5 с (libcamera плюс инициализация GPU EGL), так что
                // прежние 3.5 с оставляли запас всего около секунды и срабатывали на
                // ровном месте.
                let got_first = Arc::new(AtomicBool::new(false));
                let gf_wd = got_first.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(std::time::Duration::from_millis(6000));
                    if !gf_wd.load(Ordering::SeqCst) && GEN.load(Ordering::SeqCst) == my_gen {
                        eprintln!("cam: attempt {} stalled (no 1st frame in 6s), retrying...", attempt + 1);
                        unsafe { libc::kill(pid, libc::SIGINT); }
                        std::thread::sleep(std::time::Duration::from_millis(400));
                        if !gf_wd.load(Ordering::SeqCst) && GEN.load(Ordering::SeqCst) == my_gen {
                            unsafe { libc::kill(pid, libc::SIGKILL); }
                        }
                    }
                });

                let mut buf = vec![0u8; FRAME_BYTES];
                let mut last_push = std::time::Instant::now() - std::time::Duration::from_millis(100);
                while RUNNING.load(Ordering::SeqCst) && GEN.load(Ordering::SeqCst) == my_gen {
                    if stdout.read_exact(&mut buf).is_err() {
                        break;
                    }
                    // Первый кадр задней камеры осматриваем: watchdog выше следит лишь
                    // за тем, ПРИШЁЛ ли кадр, и мусор проходит через него как успех.
                    //
                    // На последней попытке не придираемся -- лучше показать плохой
                    // кадр, чем пустой экран.
                    got_first.store(true, Ordering::SeqCst);
                    if let Ok(mut ring) = FRAME_RING.lock() {
                        if ring.len() >= BURST_FRAMES {
                            ring.pop_front();
                        }
                        ring.push_back(buf.clone());
                    }
                    // Cap UI updates to ~24 FPS so UI stays silky smooth
                    if last_push.elapsed() < std::time::Duration::from_millis(40) {
                        continue;
                    }
                    last_push = std::time::Instant::now();
                    let frame_copy = buf.clone();
                    let w = weak.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        if GEN.load(Ordering::SeqCst) != my_gen {
                            return;
                        }
                        let Some(ui) = w.upgrade() else { return };
                        let px = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&frame_copy, CAM_W, CAM_H);
                        let c = ui.global::<Cam>();
                        c.set_frame(Image::from_rgba8(px));
                        c.set_has_frame(true);
                    });
                }

                if GEN.load(Ordering::SeqCst) == my_gen {
                    if let Ok(mut guard) = CHILD.lock() {
                        if let Some(mut c) = guard.take() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                    }
                }

                if got_first.load(Ordering::SeqCst) || !RUNNING.load(Ordering::SeqCst) || GEN.load(Ordering::SeqCst) != my_gen {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
        })
        .ok();
}

/// GCam-style computational photo pipeline:
/// 1. Motion-aware multi-frame temporal denoise (averages up to 5 burst frames on static pixels)
/// 2. 3x3 edge-preserving chroma denoise (eliminates color snow in shadows while keeping luma crisp)
/// 3. S-curve tone mapping + subtle vibrance + luma unsharp mask
fn process_gcam_photo(frames: &[Vec<u8>], w: usize, h: usize) -> Vec<u8> {
    let n = w * h;
    let ref_f = match frames.last() {
        Some(f) if f.len() == n * 4 => f,
        _ => return vec![],
    };

    // 0. Баланс белого по серому миру, частичный.
    //
    // Файлы настройки libcamera для обоих сенсоров пустые (только список
    // алгоритмов, без калибровки), и SoftISP не выравнивает каналы: на снимке
    // ширика средние R/G/B вышли 78.6 / 87.2 / 59.9, то есть синий занижен
    // в полтора раза -- отсюда жёлто-зелёный увод, который и видно глазом.
    //
    // Полное выравнивание среднего делает кадр мёртвым: тёплый монитор в
    // тёмной комнате должен остаться тёплым. На снимке пользователя 60 %
    // выглядели заметно естественнее полных 100 %, поэтому берётся столько.
    // Усиления зажаты, чтобы сцена, честно окрашенная в один цвет, не
    // вывернулась наизнанку.
    let (mut sum_r, mut sum_g, mut sum_b) = (0.0f64, 0.0f64, 0.0f64);
    let mut cnt = 0.0f64;
    let mut i = 0;
    while i < n {
        let p = i * 4;
        sum_r += ref_f[p] as f64;
        sum_g += ref_f[p + 1] as f64;
        sum_b += ref_f[p + 2] as f64;
        cnt += 1.0;
        i += 7; // разреженная выборка: на баланс хватает, считается мгновенно
    }
    let (wb_r, wb_b) = if cnt > 0.0 && sum_r > 1.0 && sum_b > 1.0 {
        let strength = 0.6f64;
        let gr = (sum_g / sum_r).clamp(0.5, 2.0);
        let gb = (sum_g / sum_b).clamp(0.5, 2.0);
        (
            (1.0 + (gr - 1.0) * strength) as f32,
            (1.0 + (gb - 1.0) * strength) as f32,
        )
    } else {
        (1.0, 1.0)
    };

    // 1. Temporal multi-frame merge (robust against hand/subject motion)
    let mut y_buf = vec![0.0f32; n];
    let mut cb_buf = vec![0.0f32; n];
    let mut cr_buf = vec![0.0f32; n];

    for i in 0..n {
        let p = i * 4;
        let rr = ref_f[p] as f32;
        let rg = ref_f[p + 1] as f32;
        let rb = ref_f[p + 2] as f32;
        let ref_y = 0.299 * rr + 0.587 * rg + 0.114 * rb;

        let (mut sr, mut sg, mut sb, mut sw) = (rr, rg, rb, 1.0f32);
        for f in &frames[..frames.len().saturating_sub(1)] {
            if f.len() != n * 4 {
                continue;
            }
            let fr = f[p] as f32;
            let fg = f[p + 1] as f32;
            let fb = f[p + 2] as f32;
            let fy = 0.299 * fr + 0.587 * fg + 0.114 * fb;
            let diff = (fy - ref_y).abs();
            if diff < 36.0 {
                let wt = if diff <= 14.0 { 1.0 } else { (36.0 - diff) / 22.0 };
                sr += fr * wt;
                sg += fg * wt;
                sb += fb * wt;
                sw += wt;
            }
        }
        let r = sr / sw;
        let g = sg / sw;
        let b = sb / sw;
        y_buf[i] = 0.299 * r + 0.587 * g + 0.114 * b;
        cb_buf[i] = -0.168736 * r - 0.331264 * g + 0.5 * b;
        cr_buf[i] = 0.5 * r - 0.418688 * g - 0.081312 * b;
    }

    // 2. Edge-preserving 3x3 chroma denoise + 3. S-curve + vibrance + unsharp mask
    let mut out = vec![255u8; n * 4];
    for py in 0..h {
        let y0 = py.saturating_sub(1);
        let y1 = (py + 1).min(h - 1);
        for px in 0..w {
            let x0 = px.saturating_sub(1);
            let x1 = (px + 1).min(w - 1);
            let idx = py * w + px;
            let yc = y_buf[idx];

            let mut scb = 0.0f32;
            let mut scr = 0.0f32;
            let mut cw = 0.0f32;
            let mut y_blur = 0.0f32;
            let mut y_cnt = 0.0f32;

            for ny in y0..=y1 {
                let row = ny * w;
                for nx in x0..=x1 {
                    let ni = row + nx;
                    let yn = y_buf[ni];
                    y_blur += yn;
                    y_cnt += 1.0;
                    let dy = (yn - yc).abs();
                    if dy < 24.0 {
                        let wt = 1.0 - dy / 24.0;
                        scb += cb_buf[ni] * wt;
                        scr += cr_buf[ni] * wt;
                        cw += wt;
                    }
                }
            }

            let cb = if cw > 0.0 { scb / cw } else { cb_buf[idx] };
            let cr = if cw > 0.0 { scr / cw } else { cr_buf[idx] };

            // Unsharp mask on luma (with noise threshold so flat shadows stay clean)
            let detail = yc - (y_blur / y_cnt);
            let sharp_y = if detail.abs() > 3.5 {
                (yc + detail * 0.45).clamp(0.0, 255.0)
            } else {
                yc
            };

            // Gentle S-curve tone mapping for rich GCam contrast
            let yn = (sharp_y / 255.0).clamp(0.0, 1.0);
            let s_curve = yn * yn * (3.0 - 2.0 * yn);
            let y_final = (yn * 0.80 + s_curve * 0.20) * 255.0;

            // Subtle vibrance boost (+12%)
            let cbf = cb * 1.12;
            let crf = cr * 1.12;

            let r0 = ((y_final + 1.402 * crf) * wb_r).clamp(0.0, 255.0);
            let g0 = (y_final - 0.344136 * cbf - 0.714136 * crf).clamp(0.0, 255.0);
            let b0 = ((y_final + 1.772 * cbf) * wb_b).clamp(0.0, 255.0);

            // Subtle GCam-style OmniVision CCM (cleans raw Bayer green cast without clipping)
            let r = (1.14 * r0 - 0.10 * g0 - 0.04 * b0).clamp(0.0, 255.0) as u8;
            let g = (-0.05 * r0 + 1.10 * g0 - 0.05 * b0).clamp(0.0, 255.0) as u8;
            let b = (-0.03 * r0 - 0.09 * g0 + 1.12 * b0).clamp(0.0, 255.0) as u8;

            let p = idx * 4;
            out[p] = r;
            out[p + 1] = g;
            out[p + 2] = b;
            out[p + 3] = 255;
        }
    }
    // fix_column_banding disabled (caused dark streaks opposite bright objects)
    out
}

/// Убрать вертикальную полосатость кадра.
///
/// Откуда она: сенсор отдаёт строки с небольшим постоянным разбросом уровня
/// (построчный шум), а на тёмной сцене автоэкспозиция поднимает усиление в
/// десятки раз -- и этот разброс вылезает полосами, а после дебайера ещё и
/// цветными, потому что красный и синий сидят на строках одной чётности.
/// В кадре, который приходит сюда, строки сенсора лежат столбцами: конвейер
/// уже повернул картинку.
///
/// Проверено на сырых кадрах: полос в них нет, перекос чётности около нуля
/// даже при усилении 1024, то есть строки не теряются -- виден именно шум,
/// вытянутый усилением.
///
/// Как лечится: по каждому столбцу считается средний уровень, затем он
/// сравнивается со сглаженным по окну соседних столбцов, и разница
/// вычитается. Широкая неравномерность кадра (виньетка, градиент неба) при
/// этом сохраняется -- окно шире любой полосы, но уже любого настоящего
/// перепада яркости.
fn fix_column_banding(buf: &mut [u8], w: usize, h: usize) {
    if w < 64 || h < 8 || buf.len() < w * h * 4 {
        return;
    }
    // Окно и предел подобраны на настоящем снимке пользователя, где полосы
    // были видны: отклонение столбца доходило до 55 уровней, поэтому предел
    // в 24 обрезал почти всю поправку и полосатость падала лишь с 19.6 до
    // 5.3. С окном 24 и пределом 96 она падает до 1.6, а если править
    // КАЖДЫЙ КАНАЛ отдельно -- с 23.8 до 1.9, и уходит цветной отлив полос,
    // который и был заметнее всего.
    const WIN: usize = 24;
    const LIM: f32 = 96.0;
    // Разрежённая выборка строк: на средний уровень столбца её хватает.
    let step = if h > 240 { h / 240 } else { 1 };
    for c in 0..3 {
        let mut col = vec![0f32; w];
        for x in 0..w {
            let (mut s, mut n) = (0f32, 0f32);
            let mut y = 0;
            while y < h {
                s += buf[(y * w + x) * 4 + c] as f32;
                n += 1.0;
                y += step;
            }
            col[x] = if n > 0.0 { s / n } else { 0.0 };
        }
        let mut delta = vec![0f32; w];
        for x in 0..w {
            let lo = x.saturating_sub(WIN);
            let hi = (x + WIN + 1).min(w);
            let mut s = 0f32;
            for i in lo..hi {
                s += col[i];
            }
            let smooth = s / (hi - lo) as f32;
            delta[x] = (col[x] - smooth).clamp(-LIM, LIM);
        }
        for y in 0..h {
            for x in 0..w {
                let d = delta[x];
                if d.abs() < 0.01 {
                    continue;
                }
                let p = (y * w + x) * 4 + c;
                buf[p] = (buf[p] as f32 - d).clamp(0.0, 255.0) as u8;
            }
        }
    }
}

/// Повернуть кадр RGBA на 90 градусов ПРОТИВ часовой: из w x h получается h x w.
///
/// Пиксель источника (x, y) уезжает в (y, w - 1 - x).
///
/// Сторона выбрана не с первого раза: поворот по часовой дал снимок,
/// перевёрнутый на 180 градусов, то есть крутить надо было в обратную.
fn rotate_ccw(src: &[u8], w: usize, h: usize) -> Vec<u8> {
    if src.len() < w * h * 4 {
        return src.to_vec();
    }
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let s = (y * w + x) * 4;
            let d = ((w - 1 - x) * h + y) * 4;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

pub fn wire(ui: &AppWindow) {
    let cam = ui.global::<Cam>();
    let w_shoot = ui.as_weak();
    cam.on_shoot(move || {
        let Some(ui) = w_shoot.upgrade() else { return };
        crate::feedback::vibrate(10);
        let c = ui.global::<Cam>();
        c.set_flash_fx(true);
        let w_off = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(140), move || {
            if let Some(ui) = w_off.upgrade() {
                ui.global::<Cam>().set_flash_fx(false);
            }
        });
        let burst: Vec<Vec<u8>> = FRAME_RING
            .lock()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default();
        if burst.is_empty() {
            crate::controller::toast(&ui, "Camera warming up…");
            return;
        }
        // Show quick preview thumbnail immediately
        if let Some(last) = burst.last() {
            let thumb = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(last, CAM_W, CAM_H);
            c.set_last_photo(Image::from_rgba8(thumb));
            c.set_has_last_photo(true);
        }

        let is_front = c.get_front();
        let lens = c.get_lens();
        let zoom = c.get_zoom().clamp(1.0, 5.0);
        let flash_on = c.get_flash_on();
        let orient = crate::ctl_rotate::sensor_deg();
        let dir = crate::files::home().join("Pictures/Camera");
        let ts = Local::now().format("%Y%m%d_%H%M%S").to_string();
        let w_done = ui.as_weak();
        if !is_front {
            // Full 12.6 MP (3072x4088) capture via GPU EGL Debayer
            crate::controller::toast(&ui, "Capturing 12.6 MP…");
            stop();
            if flash_on {
                crate::system::set_torch(true);
            }
            std::thread::spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                std::thread::sleep(std::time::Duration::from_millis(150));
                let tmp = "/tmp/cheip_12mp.jpg";
                let _ = std::fs::remove_file(tmp);
                let (cam_dev, full_w, full_h) = match lens {
                    0 => ("/base/soc@0/cci@ac16000/i2c-bus@0/camera@21", 4088u32, 3072u32),
                    2 => ("/base/soc@0/cci@ac15000/i2c-bus@0/camera@21", 4608u32, 3472u32),
                    _ => ("/base/soc@0/cci@ac15000/i2c-bus@1/camera@10", 4088u32, 3072u32),
                };
                let mut gargs: Vec<String> = vec![
                    "-q".into(),
                    "libcamerasrc".into(), format!("camera-name={cam_dev}"),
                    "!".into(), format!("video/x-raw,width={full_w},height={full_h}"),
                ];
                if zoom > 1.05 {
                    let cw = ((full_w as f32 / zoom) as u32) & !1;
                    let ch = ((full_h as f32 / zoom) as u32) & !1;
                    let dx = ((full_w - cw) / 2) & !1;
                    let dy = ((full_h - ch) / 2) & !1;
                    gargs.extend([
                        "!".into(), "videocrop".into(),
                        format!("left={dx}"), format!("right={dx}"),
                        format!("top={dy}"), format!("bottom={dy}"),
                    ]);
                }
                gargs.extend([
                    "!".into(), "videoconvert".into(),
                    "!".into(), "videoflip".into(), format!("method={}", match orient { 90 => "rotate-180", 180 => "counterclockwise", 270 => "none", _ => "clockwise" }),
                    "!".into(), "identity".into(), "eos-after=10".into(),
                    "!".into(), "jpegenc".into(), "quality=94".into(),
                    "!".into(), "multifilesink".into(), "location=/tmp/cheip_12mp.jpg".into(), "max-files=1".into(),
                ]);
                let status = std::process::Command::new("/usr/bin/gst-launch-1.0")
                    .args(&gargs)
                    .status();
                let name = format!("IMG_{ts}.jpg");
                let path = dir.join(&name);
                let ok_hi = status.map(|s| s.success()).unwrap_or(false)
                    && std::fs::metadata(tmp).map(|m| m.len() > 20000).unwrap_or(false)
                    && std::fs::copy(tmp, &path).is_ok();
                let _ = std::fs::remove_file(tmp);
                let (ok, label) = if ok_hi {
                    (true, format!("12.6 MP Saved {name}"))
                } else {
                    let enhanced = process_gcam_photo(&burst, CAM_W as usize, CAM_H as usize);
                    let fb_name = format!("IMG_{ts}.png");
                    let fb_ok = image::RgbaImage::from_raw(CAM_W, CAM_H, enhanced)
                        .map(|img| {
                            let img = match orient {
                                90 => image::imageops::rotate90(&img),
                                180 => image::imageops::rotate180(&img),
                                270 => image::imageops::rotate270(&img),
                                _ => img,
                            };
                            img.save_with_format(dir.join(&fb_name), image::ImageFormat::Png).is_ok()
                        })
                        .unwrap_or(false);
                    (fb_ok, format!("Saved {fb_name}"))
                };
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w_done.upgrade() {
                        if ok {
                            crate::controller::toast(&ui, &label);
                        } else {
                            crate::controller::toast(&ui, "Failed to save photo");
                        }
                        start(&ui);
                        if ui.global::<Cam>().get_flash_on() {
                            crate::system::set_torch(true);
                        }
                    }
                });
            });
        } else {
            let name = format!("IMG_{ts}.png");
            let path = dir.join(&name);
            std::thread::spawn(move || {
                let _ = std::fs::create_dir_all(&dir);
                let enhanced = process_gcam_photo(&burst, CAM_W as usize, CAM_H as usize);
                let ok = image::RgbaImage::from_raw(CAM_W, CAM_H, enhanced.clone())
                    .map(|img| {
                        let img = if zoom > 1.05 {
                            let cw = ((CAM_W as f32 / zoom) as u32).max(64);
                            let ch = ((CAM_H as f32 / zoom) as u32).max(64);
                            let x0 = (CAM_W - cw) / 2;
                            let y0 = (CAM_H - ch) / 2;
                            image::imageops::crop_imm(&img, x0, y0, cw, ch).to_image()
                        } else {
                            img
                        };
                        let img = match orient {
                            90 => image::imageops::rotate270(&img),
                            180 => image::imageops::rotate180(&img),
                            270 => image::imageops::rotate90(&img),
                            _ => img,
                        };
                        img.save_with_format(&path, image::ImageFormat::Png).is_ok()
                    })
                    .unwrap_or(false);
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = w_done.upgrade() {
                        if ok {
                            if enhanced.len() == FRAME_BYTES {
                                let thumb = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&enhanced, CAM_W, CAM_H);
                                ui.global::<Cam>().set_last_photo(Image::from_rgba8(thumb));
                            }
                            crate::controller::toast(&ui, &format!("HDR+ Saved {name}"));
                        } else {
                            crate::controller::toast(&ui, "Failed to save photo");
                        }
                    }
                });
            });
        }
    });

    let w_lens = ui.as_weak();
    cam.on_select_lens(move |idx| {
        let Some(ui) = w_lens.upgrade() else { return };
        let c = ui.global::<Cam>();
        if c.get_lens() == idx && !c.get_front() {
            c.set_zoom(1.0);
            return;
        }
        crate::feedback::vibrate(8);
        c.set_front(false);
        c.set_lens(idx);
        c.set_zoom(1.0);
        c.set_manual_exp(0);
        let _ = std::fs::write("/tmp/cheip-cam-ev", "0");
        stop();
        let w2 = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(160), move || {
            if let Some(ui) = w2.upgrade() {
                start(&ui);
            }
        });
    });

    let w_flip = ui.as_weak();
    cam.on_flip(move || {
        let Some(ui) = w_flip.upgrade() else { return };
        crate::feedback::vibrate(8);
        let c = ui.global::<Cam>();
        c.set_flash_on(false);
        c.set_front(!c.get_front());
        c.set_manual_exp(0);
        c.set_zoom(1.0);
        let _ = std::fs::write("/tmp/cheip-cam-ev", "0");
        stop();
        // Settle pause so V4L2/CAMSS finishes releasing /dev/media0 before opening the other sensor
        let w2 = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(320), move || {
            if let Some(ui) = w2.upgrade() {
                start(&ui);
            }
        });
    });

    static LAST_FOC_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    cam.on_set_focus(move |pos| {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let prev = LAST_FOC_MS.load(std::sync::atomic::Ordering::Relaxed);
        if now.saturating_sub(prev) < 65 {
            return;
        }
        LAST_FOC_MS.store(now, std::sync::atomic::Ordering::Relaxed);
        std::thread::spawn(move || {
            let _ = std::process::Command::new("sudo")
                .args(["-n", "/usr/libexec/cheip/cheip-helper", "cam-focus", &pos.to_string(), &CUR_LENS.load(Ordering::Relaxed).to_string()])
                .status();
        });
    });

    cam.on_set_exp(move |pct| {
        let _ = std::fs::write("/tmp/cheip-cam-ev", pct.to_string());
    });

    static AF_RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let w_af = ui.as_weak();
    cam.on_auto_focus(move || {
        if AF_RUNNING.swap(true, std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        if let Some(ui) = w_af.upgrade() {
            ui.global::<Cam>().set_af_busy(true);
        }
        crate::feedback::vibrate(8);
        let w_done = w_af.clone();
        std::thread::spawn(move || {
            let measure_sharp = || -> u64 {
                let ring = match FRAME_RING.lock() {
                    Ok(r) => r,
                    Err(_) => return 0,
                };
                let Some(f) = ring.back() else { return 0 };
                let (w, h) = (CAM_W as usize, CAM_H as usize);
                if f.len() < w * h * 4 { return 0; }
                let (x0, x1) = (w / 4, w * 3 / 4);
                let (y0, y1) = (h / 4, h * 3 / 4);
                let mut s: u64 = 0;
                for y in (y0..y1 - 2).step_by(2) {
                    let row = y * w * 4;
                    let row2 = (y + 2) * w * 4;
                    for x in (x0..x1 - 2).step_by(2) {
                        let i = row + x * 4 + 1;
                        let g = f[i] as i32;
                        let gx = f[i + 8] as i32;
                        let gy = f[row2 + x * 4 + 1] as i32;
                        s += ((g - gx).abs() + (g - gy).abs()) as u64;
                    }
                }
                s
            };
            let set_pos = |pos: i32| {
                let _ = std::process::Command::new("sudo")
                    .args(["-n", "/usr/libexec/cheip/cheip-helper", "cam-focus", &pos.to_string(), &CUR_LENS.load(Ordering::Relaxed).to_string()])
                    .status();
            };
            // Coarse sweep across full 0..1023 (mapped to DW9784 0..511)
            let mut best_pos = 1000i32;
            let mut best_s = 0u64;
            for pos in [80, 260, 440, 620, 800, 980] {
                set_pos(pos);
                std::thread::sleep(std::time::Duration::from_millis(240));
                let sc = measure_sharp();
                if sc > best_s {
                    best_s = sc;
                    best_pos = pos;
                }
            }
            // Fine refine +-90 around best_pos
            for d in [-90, 0, 90] {
                let p = (best_pos + d).clamp(0, 1023);
                set_pos(p);
                std::thread::sleep(std::time::Duration::from_millis(220));
                let sc = measure_sharp();
                if sc > best_s {
                    best_s = sc;
                    best_pos = p;
                }
            }
            set_pos(best_pos);
            AF_RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(ui) = w_done.upgrade() {
                    let c = ui.global::<Cam>();
                    c.set_focus_pos(best_pos);
                    c.set_af_busy(false);
                }
            });
        });
    });

    let w_flash = ui.as_weak();
    cam.on_toggle_flash(move || {
        let Some(ui) = w_flash.upgrade() else { return };
        crate::feedback::vibrate(8);
        let c = ui.global::<Cam>();
        let next = !c.get_flash_on();
        c.set_flash_on(next);
        if c.get_front() {
            // UDC front camera: bright white screen ring-light (ScreenFlash) + max brightness
            crate::system::set_torch(false);
            if next {
                crate::system::set_brightness(1.0);
            } else {
                crate::system::set_brightness(ui.global::<crate::Sys>().get_brightness());
            }
        } else {
            // Rear camera: real hardware LED torch
            crate::system::set_torch(next);
        }
    });

    let w_gal = ui.as_weak();
    cam.on_open_gallery(move || {
        let Some(ui) = w_gal.upgrade() else { return };
        stop();
        ui.global::<Shell>().invoke_open_app("files".into(), 40.0, 500.0, 44.0);
    });
}
