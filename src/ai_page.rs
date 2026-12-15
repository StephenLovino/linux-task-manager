/* ai_page.rs
 *
 * Local AI page (fork): live view and control of a local model router that answers on
 * 127.0.0.1:8092 (GET /router/status, GET /metrics, POST /router/switch?to=..., POST /router/stop).
 * The page stays hidden on computers where no such router answers.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::cell::{Cell, RefCell};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::{gdk, glib, prelude::*};

use crate::i18n::i18n;
use crate::settings;
use crate::magpie_client::Readings;
use crate::performance_page::widgets::{AnimationFrame, DatasetGroup, GraphWidget};
use crate::DataType;

const ROUTER: &str = "127.0.0.1:8092";
const MODELS: [(&str, &str); 6] =
    [("light", "Base · Strata"), ("xhigh", "Swift · Strata"), ("uncensored", "Uncensored · Strata"),
     ("basalt", "Base · Basalt"), ("swift_basalt", "Swift · Basalt"), ("uncensored_basalt", "Uncensored · Basalt")];
const BASE_COLOR: [f32; 3] = [0x9a as f32 / 255., 0x6b as f32 / 255., 0xf0 as f32 / 255.];

// ---------------------------------------------------------------------------------------------
// A tiny HTTP/1.0 client for localhost and just enough JSON reading for the router's answers
// ---------------------------------------------------------------------------------------------

fn http(method: &str, path: &str, timeout: Duration) -> Option<(u16, String)> {
    let addr = ROUTER.parse().ok()?;
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
    s.set_read_timeout(Some(timeout)).ok()?;
    s.set_write_timeout(Some(Duration::from_secs(2))).ok()?;
    let req = format!(
        "{method} {path} HTTP/1.0\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    s.write_all(req.as_bytes()).ok()?;
    let mut buf = Vec::new();
    s.read_to_end(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf).into_owned();
    let (head, body) = text.split_once("\r\n\r\n")?;
    let code = head.split_whitespace().nth(1)?.parse().ok()?;
    let body = if head.to_ascii_lowercase().contains("transfer-encoding: chunked") {
        dechunk(body)
    } else {
        body.to_string()
    };
    Some((code, body))
}

fn dechunk(mut body: &str) -> String {
    let mut out = String::new();
    while let Some((size, rest)) = body.split_once("\r\n") {
        let Ok(n) = usize::from_str_radix(size.trim(), 16) else { break };
        if n == 0 || rest.len() < n {
            break;
        }
        out.push_str(&rest[..n]);
        body = rest[n..].trim_start_matches("\r\n");
    }
    out
}

/// The text after `"key":`, or None.
fn after_key<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let needle = format!("\"{key}\"");
    let mut from = 0;
    while let Some(at) = json[from..].find(&needle) {
        let rest = json[from + at + needle.len()..].trim_start();
        if let Some(rest) = rest.strip_prefix(':') {
            return Some(rest.trim_start());
        }
        from += at + needle.len();
    }
    None
}

/// The `{...}` object stored under `key`.
fn object<'a>(json: &'a str, key: &str) -> Option<&'a str> {
    let rest = after_key(json, key)?;
    if !rest.starts_with('{') {
        return None;
    }
    let (mut depth, mut in_str, mut escaped) = (0, false, false);
    for (i, c) in rest.char_indices() {
        if in_str {
            match c {
                _ if escaped => escaped = false,
                '\\' => escaped = true,
                '"' => in_str = false,
                _ => {}
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&rest[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn num(json: &str, key: &str) -> Option<f64> {
    let rest = after_key(json, key)?;
    let end = rest
        .find(|c: char| !(c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')))
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

fn string(json: &str, key: &str) -> Option<String> {
    let rest = after_key(json, key)?.strip_prefix('"')?;
    let mut out = String::new();
    let mut escaped = false;
    for c in rest.chars() {
        match c {
            _ if escaped => {
                out.push(match c {
                    'n' => ' ',
                    other => other,
                });
                escaped = false;
            }
            '\\' => escaped = true,
            '"' => return Some(out),
            other => out.push(other),
        }
    }
    None
}

// ---------------------------------------------------------------------------------------------
// What the background thread reads every second
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Default)]
struct Metrics {
    output_tokens: f64,
    decode_ms: f64,
    prompt_tokens: f64,
    reused: f64,
    prompt_ms: f64,
    requests: f64,
    busy: bool,
    queued: f64,
    held: f64,
    max_context: f64,
}

#[derive(Clone, Default)]
struct Sample {
    reachable: bool,
    phase: String,
    active: Option<String>,
    title: Option<String>,
    inflight: f64,
    error: Option<String>,
    loading_for: Option<f64>,
    metrics: Option<Metrics>,
}

fn read_sample() -> Sample {
    let Some((_, status)) = http("GET", "/router/status", Duration::from_secs(2)) else {
        return Sample::default();
    };
    let mut s = Sample {
        reachable: status.contains("\"phase\""),
        phase: string(&status, "phase").unwrap_or_default(),
        active: string(&status, "active"),
        title: string(&status, "title"),
        inflight: num(&status, "inflight").unwrap_or(0.),
        error: string(&status, "error"),
        loading_for: num(&status, "loading_for_s"),
        metrics: None,
    };
    if s.phase == "ready" {
        if let Some((200, m)) = http("GET", "/metrics", Duration::from_secs(2)) {
            let totals = object(&m, "totals").unwrap_or("");
            let live = object(&m, "live").unwrap_or("");
            let engine = object(&m, "engine").unwrap_or("");
            s.metrics = Some(Metrics {
                // Strata names; Basalt (same /metrics shape) says "written" and "prompt"
                output_tokens: num(totals, "output_tokens").or_else(|| num(totals, "written")).unwrap_or(0.),
                decode_ms: num(totals, "decode_ms").unwrap_or(0.),
                prompt_tokens: num(totals, "prompt_tokens").or_else(|| num(totals, "prompt")).unwrap_or(0.),
                reused: num(totals, "reused").unwrap_or(0.),
                prompt_ms: num(totals, "prompt_ms").unwrap_or(0.),
                requests: num(totals, "requests").unwrap_or(0.),
                busy: string(live, "state").map(|st| st != "idle").unwrap_or(false),
                queued: num(live, "queued").unwrap_or(0.),
                held: num(live, "prompt_total").or_else(|| num(live, "prompt_tokens")).unwrap_or(0.)
                    + num(live, "generated").unwrap_or(0.),
                max_context: num(engine, "max_context").unwrap_or(0.),
            });
        }
    }
    s
}

enum Command {
    Switch(&'static str),
    Stop,
}

// ---------------------------------------------------------------------------------------------
// The page
// ---------------------------------------------------------------------------------------------

struct Stat {
    value: gtk::Label,
}

pub struct AiPage {
    pub root: gtk::Box,
    /// Set by the window: the sidebar button, shown once a router answers.
    pub nav_button: RefCell<Option<gtk::Widget>>,
    model_label: gtk::Label,
    peak_label: gtk::Label,
    graph: GraphWidget,
    status: Stat,
    output_speed: Stat,
    prompt_speed: Stat,
    requests: Stat,
    context: Stat,
    queued: Stat,
    ram: Stat,
    vram: Stat,
    reused: Stat,
    load_buttons: Vec<(&'static str, gtk::Button)>,
    stop_button: gtk::Button,
    note: gtk::Label,
    samples: RefCell<Option<mpsc::Receiver<Sample>>>,
    commands: mpsc::Sender<Command>,
    busy_command: Rc<Cell<bool>>,
    command_result: RefCell<Option<mpsc::Receiver<String>>>,
    command_result_tx: mpsc::Sender<String>,
    last: RefCell<Option<(Metrics, Instant)>>,
    last_speed: Cell<f64>,
    last_prompt_speed: Cell<f64>,
    peak: Cell<f64>,
    current: RefCell<Sample>,
}

fn stat(grid: &gtk::Grid, title: &str, col: i32, row: i32) -> Stat {
    let b = gtk::Box::new(gtk::Orientation::Vertical, 3);
    let caption = gtk::Label::new(Some(&i18n(title)));
    caption.add_css_class("caption");
    caption.set_halign(gtk::Align::Start);
    let value = gtk::Label::new(Some("–"));
    value.add_css_class("title-4");
    value.set_halign(gtk::Align::Start);
    value.set_selectable(true);
    b.append(&caption);
    b.append(&value);
    grid.attach(&b, col, row, 1, 1);
    Stat { value }
}

fn tokens(n: f64) -> String {
    if n >= 1_000_000. {
        format!("{:.1}M", n / 1_000_000.)
    } else if n >= 10_000. {
        format!("{:.0}K", n / 1_000.)
    } else if n >= 1_000. {
        format!("{:.1}K", n / 1_000.)
    } else {
        format!("{n:.0}")
    }
}

impl AiPage {
    pub fn new() -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
        root.set_margin_top(14);
        root.set_margin_bottom(14);
        root.set_margin_start(22);
        root.set_margin_end(22);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 20);
        let title = gtk::Label::new(Some(&i18n("Local AI")));
        title.add_css_class("title-1");
        title.set_hexpand(true);
        title.set_halign(gtk::Align::Start);
        let model_label = gtk::Label::new(Some(&i18n("No model loaded")));
        model_label.add_css_class("title-3");
        model_label.set_halign(gtk::Align::End);
        header.append(&title);
        header.append(&model_label);
        root.append(&header);

        let caption_row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        let caption = gtk::Label::new(Some(&i18n("Output speed (tokens per second)")));
        caption.add_css_class("caption");
        caption.set_hexpand(true);
        caption.set_halign(gtk::Align::Start);
        let peak_label = gtk::Label::new(None);
        peak_label.add_css_class("caption");
        caption_row.append(&caption);
        caption_row.append(&peak_label);
        root.append(&caption_row);

        let settings = settings!();
        let graph = GraphWidget::new(None);
        graph.set_vexpand(true);
        graph.set_hexpand(true);
        graph.set_height_request(180);
        graph.set_scroll(true);
        graph.set_base_color(gdk::RGBA::new(BASE_COLOR[0], BASE_COLOR[1], BASE_COLOR[2], 1.));
        graph.add_dataset(DatasetGroup::new());
        graph.connect_to_settings(&settings);
        graph.set_all_datasets_max_scale(20.);
        root.append(&graph);

        let grid = gtk::Grid::new();
        grid.set_row_spacing(14);
        grid.set_column_spacing(36);
        grid.set_margin_top(8);
        grid.add_css_class("layout-grid");
        let status = stat(&grid, "Status", 0, 0);
        let output_speed = stat(&grid, "Output speed", 1, 0);
        let prompt_speed = stat(&grid, "Reading speed", 2, 0);
        let requests = stat(&grid, "Requests", 3, 0);
        let context = stat(&grid, "Context in use", 0, 1);
        let queued = stat(&grid, "Waiting", 1, 1);
        let ram = stat(&grid, "Memory", 2, 1);
        let vram = stat(&grid, "GPU memory", 3, 1);
        let reused = stat(&grid, "Prompt reused from cache", 4, 0);
        root.append(&grid);

        let controls = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        controls.set_margin_top(10);
        // one row of models per engine, so six full names don't force a wide window
        let grid = gtk::Grid::new();
        grid.set_column_spacing(8);
        grid.set_row_spacing(8);
        let mut load_buttons = Vec::new();
        for (row, engine) in ["Strata", "Basalt"].into_iter().enumerate() {
            let caption = gtk::Label::new(Some(&format!("{} {engine}:", i18n("Load on"))));
            caption.add_css_class("dim-label");
            caption.set_halign(gtk::Align::Start);
            grid.attach(&caption, 0, row as i32, 1, 1);
            let names = MODELS.iter().filter(|(_, n)| n.ends_with(engine));
            for (col, &(key, name)) in names.enumerate() {
                let b = gtk::Button::with_label(&i18n(name));
                grid.attach(&b, col as i32 + 1, row as i32, 1, 1);
                load_buttons.push((key, b));
            }
        }
        controls.append(&grid);
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        // Opens the speed dashboard (http://127.0.0.1:8099) in the browser, starting it first if needed.
        // Runs on the host: the sandbox can't start the dashboard's Python script itself.
        let dashboard_button = gtk::Button::with_label(&i18n("Open dashboard"));
        dashboard_button.set_tooltip_text(Some(&i18n("Speed dashboard in your browser (127.0.0.1:8099)")));
        dashboard_button.connect_clicked(|_| {
            let script = "s=\"$HOME/strata-linux/open-dashboard.sh\"; \
                          if [ -x \"$s\" ]; then exec \"$s\"; else exec xdg-open http://127.0.0.1:8099; fi";
            match std::process::Command::new("flatpak-spawn").args(["--host", "sh", "-c", script]).spawn() {
                Ok(mut child) => {
                    std::thread::spawn(move || {
                        let _ = child.wait();
                    });
                }
                Err(e) => glib::g_warning!("MissionCenter::AiPage", "could not open the dashboard: {e}"),
            }
        });
        actions.append(&dashboard_button);
        let stop_button = gtk::Button::with_label(&i18n("Stop model"));
        stop_button.add_css_class("destructive-action");
        actions.append(&stop_button);
        root.append(&controls);
        root.append(&actions);

        let note = gtk::Label::new(None);
        note.add_css_class("caption");
        note.add_css_class("dim-label");
        note.set_halign(gtk::Align::Start);
        note.set_wrap(true);
        root.append(&note);

        // background reader: one sample a second
        let (sample_tx, sample_rx) = mpsc::channel();
        std::thread::spawn(move || loop {
            if sample_tx.send(read_sample()).is_err() {
                break;
            }
            std::thread::sleep(Duration::from_secs(1));
        });

        // commands run on their own thread (loading a model takes a minute)
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (result_tx, result_rx) = mpsc::channel::<String>();
        let worker_result = result_tx.clone();
        std::thread::spawn(move || {
            for cmd in cmd_rx {
                let answer = match cmd {
                    Command::Stop => http("POST", "/router/stop", Duration::from_secs(600)),
                    Command::Switch(key) => {
                        http("POST", &format!("/router/switch?to={key}"), Duration::from_secs(700))
                    }
                };
                let msg = match answer {
                    Some((200, _)) => String::new(),
                    Some((_, body)) => string(&body, "error").unwrap_or_else(|| body.chars().take(200).collect()),
                    None => i18n("The local AI router did not answer."),
                };
                if worker_result.send(msg).is_err() {
                    break;
                }
            }
        });

        let page = Rc::new(Self {
            root,
            nav_button: RefCell::new(None),
            model_label,
            peak_label,
            graph,
            status,
            output_speed,
            prompt_speed,
            requests,
            context,
            queued,
            ram,
            vram,
            reused,
            load_buttons,
            stop_button,
            note,
            samples: RefCell::new(Some(sample_rx)),
            commands: cmd_tx,
            busy_command: Rc::new(Cell::new(false)),
            command_result: RefCell::new(Some(result_rx)),
            command_result_tx: result_tx,
            last: RefCell::new(None),
            last_speed: Cell::new(0.),
            last_prompt_speed: Cell::new(0.),
            peak: Cell::new(0.),
            current: RefCell::new(Sample::default()),
        });

        for (key, button) in &page.load_buttons {
            let key = *key;
            let weak = Rc::downgrade(&page);
            button.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.ask_switch(key);
                }
            });
        }
        {
            let weak = Rc::downgrade(&page);
            page.stop_button.connect_clicked(move |_| {
                if let Some(page) = weak.upgrade() {
                    page.ask_stop();
                }
            });
        }

        let weak = Rc::downgrade(&page);
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(page) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            page.poll();
            glib::ControlFlow::Continue
        });

        let _ = &page.command_result_tx;
        page
    }

    fn parent_window(&self) -> Option<gtk::Window> {
        self.root.root().and_downcast::<gtk::Window>()
    }

    fn run(&self, cmd: Command, note: String) {
        self.busy_command.set(true);
        self.note.set_text(&note);
        let _ = self.commands.send(cmd);
        self.refresh_buttons();
    }

    fn confirm(&self, message: String, detail: String, action: String, on_yes: impl Fn() + 'static) {
        let dialog = gtk::AlertDialog::builder()
            .modal(true)
            .message(&message)
            .detail(&detail)
            .buttons([i18n("Cancel"), action])
            .cancel_button(0)
            .default_button(0)
            .build();
        dialog.choose(self.parent_window().as_ref(), None::<&gtk::gio::Cancellable>, move |r| {
            if let Ok(1) = r {
                on_yes();
            }
        });
    }

    fn ask_switch(self: &Rc<Self>, key: &'static str) {
        let name = MODELS.iter().find(|(k, _)| *k == key).map(|(_, n)| i18n(n)).unwrap_or_default();
        let current = self.current.borrow().clone();
        let weak = Rc::downgrade(self);
        let loading_name = name.clone();
        let go = move || {
            if let Some(page) = weak.upgrade() {
                page.run(Command::Switch(key), format!("{} {}…", i18n("Loading"), loading_name));
            }
        };
        match current.title.as_ref().filter(|_| current.phase != "off") {
            Some(running) => self.confirm(
                format!("{} {}?", i18n("Switch to"), name),
                format!(
                    "{} {}. {}",
                    i18n("This stops"),
                    running,
                    i18n("Answers in progress finish first. Loading takes about a minute and needs about 17 GB of free memory.")
                ),
                i18n("Switch"),
                go,
            ),
            None => go(),
        }
    }

    fn ask_stop(self: &Rc<Self>) {
        let current = self.current.borrow().clone();
        let running = current.title.unwrap_or_else(|| i18n("the model"));
        let weak = Rc::downgrade(self);
        self.confirm(
            format!("{} {}?", i18n("Stop"), running),
            i18n("Answers in progress finish first. Apps that use the local AI (like Codex) load a model again on their next request."),
            i18n("Stop"),
            move || {
                if let Some(page) = weak.upgrade() {
                    page.run(Command::Stop, i18n("Stopping…"));
                }
            },
        );
    }

    fn refresh_buttons(&self) {
        let s = self.current.borrow();
        let busy = self.busy_command.get() || s.phase == "loading";
        for (key, b) in &self.load_buttons {
            let active = s.active.as_deref() == Some(*key) && s.phase == "ready";
            if active {
                b.add_css_class("suggested-action");
            } else {
                b.remove_css_class("suggested-action");
            }
            b.set_sensitive(s.reachable && !busy && !active);
        }
        self.stop_button
            .set_sensitive(s.reachable && !busy && s.phase != "off" && s.phase.len() > 0);
    }

    fn poll(&self) {
        if let Some(rx) = self.command_result.borrow().as_ref() {
            while let Ok(msg) = rx.try_recv() {
                self.busy_command.set(false);
                self.note.set_text(&msg);
            }
        }

        let mut latest = None;
        if let Some(rx) = self.samples.borrow().as_ref() {
            while let Ok(s) = rx.try_recv() {
                latest = Some(s);
            }
        }
        let Some(s) = latest else { return };

        if s.reachable {
            if let Some(nav) = self.nav_button.borrow().as_ref() {
                nav.set_visible(true);
            }
        }

        // speeds from the change in totals since the last sample
        let mut speed = 0.;
        if let Some(m) = s.metrics {
            let now = Instant::now();
            if let Some((prev, _)) = self.last.borrow().as_ref() {
                let dms = m.decode_ms - prev.decode_ms;
                let dtok = m.output_tokens - prev.output_tokens;
                if dms > 0. && dtok > 0. {
                    speed = dtok * 1000. / dms;
                    self.last_speed.set(speed);
                }
                let pms = m.prompt_ms - prev.prompt_ms;
                let ptok = (m.prompt_tokens - m.reused) - (prev.prompt_tokens - prev.reused);
                if pms > 0. && ptok > 0. {
                    self.last_prompt_speed.set(ptok * 1000. / pms);
                }
            }
            self.last.replace(Some((m, now)));
        } else {
            self.last.replace(None);
        }
        if speed > self.peak.get() {
            self.peak.set(speed);
        }
        self.graph.add_data_point(vec![vec![speed as f32]]);
        self.graph.set_all_datasets_max_scale((self.peak.get() * 1.15).max(20.) as f32);
        if self.peak.get() > 0. {
            self.peak_label
                .set_text(&format!("{} {:.0} {}", i18n("Peak"), self.peak.get(), i18n("tokens/s")));
        }

        let status = if !s.reachable {
            i18n("Router not running")
        } else {
            match s.phase.as_str() {
                "ready" if s.metrics.map(|m| m.busy).unwrap_or(false) || s.inflight > 0. => i18n("Answering"),
                "ready" => i18n("Ready"),
                "loading" => format!(
                    "{} ({}s)",
                    i18n("Loading"),
                    s.loading_for.map(|v| v as i64).unwrap_or(0)
                ),
                "off" => i18n("No model loaded"),
                other => other.to_string(),
            }
        };
        self.status.value.set_text(&status);
        self.model_label.set_text(
            &s.title
                .clone()
                .filter(|_| s.phase != "off")
                .unwrap_or_else(|| i18n("No model loaded")),
        );

        let have = s.metrics.is_some();
        let dash = || "–".to_string();
        self.output_speed.value.set_text(&if have && self.last_speed.get() > 0. {
            format!("{:.1} {}", self.last_speed.get(), i18n("tokens/s"))
        } else {
            dash()
        });
        self.prompt_speed.value.set_text(&if have && self.last_prompt_speed.get() > 0. {
            format!("{:.0} {}", self.last_prompt_speed.get(), i18n("tokens/s"))
        } else {
            dash()
        });
        if let Some(m) = s.metrics {
            self.requests.value.set_text(&format!("{:.0}", m.requests));
            self.queued.value.set_text(&format!("{:.0}", m.queued));
            self.context.value.set_text(&if m.max_context > 0. {
                format!(
                    "{} / {} ({:.0}%)",
                    tokens(m.held),
                    tokens(m.max_context),
                    m.held * 100. / m.max_context
                )
            } else {
                tokens(m.held)
            });
            self.reused.value.set_text(&if m.prompt_tokens > 0. {
                format!("{:.0}%", m.reused * 100. / m.prompt_tokens)
            } else {
                dash()
            });
        } else {
            for st in [&self.requests, &self.queued, &self.context, &self.reused] {
                st.value.set_text("–");
            }
            if s.phase != "ready" {
                self.last_speed.set(0.);
                self.last_prompt_speed.set(0.);
            }
        }

        if !self.busy_command.get() {
            if let Some(err) = s.error.as_ref().filter(|e| !e.is_empty()) {
                self.note.set_text(err);
            }
        }

        self.current.replace(s);
        self.refresh_buttons();
    }

    /// Memory of the model processes, from Task Manager's own process readings.
    pub fn update(&self, readings: &Readings) {
        let (mut ram, mut vram, mut found) = (0u64, 0u64, false);
        for p in readings.running_processes.values() {
            if p.name == "strata" || p.name == "strata-vision" || p.name == "basalt" {
                ram += p.usage_stats.memory_usage;
                vram += p.usage_stats.gpu_memory_usage;
                found = true;
            }
        }
        if found {
            self.ram
                .value
                .set_text(&crate::to_human_readable_nice(ram as f32, &DataType::MemoryBytes));
            self.vram
                .value
                .set_text(&crate::to_human_readable_nice(vram as f32, &DataType::MemoryBytes));
        } else {
            self.ram.value.set_text("–");
            self.vram.value.set_text("–");
        }
    }

    pub fn update_animation(&self, ticks: AnimationFrame) {
        self.graph.update_animation(ticks);
    }
}
