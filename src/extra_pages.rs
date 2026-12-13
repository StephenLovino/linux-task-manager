/* extra_pages.rs
 *
 * Windows 11 Task Manager-style pages that Mission Center does not have:
 * App history, Startup apps, Users and Details (fork: win11-task-manager-ui).
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Instant;

use gtk::{gio, glib, prelude::*};

use crate::i18n::i18n;
use crate::magpie_client::Readings;
use crate::DataType;

const CPU_HEAT: [f32; 5] = [1., 10., 25., 50., 75.];
const MIB: f32 = 1024. * 1024.;
const MEM_HEAT: [f32; 5] = [50. * MIB, 200. * MIB, 500. * MIB, 1024. * MIB, 2048. * MIB];
const DISK_HEAT: [f32; 5] = [0.1 * MIB, MIB, 10. * MIB, 50. * MIB, 100. * MIB];
const NET_HEAT: [f32; 5] = [10240., 102400., MIB, 10. * MIB, 50. * MIB];

// ---------------------------------------------------------------------------------------------
// A small sortable, live-updating table used by all four pages
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Default)]
pub struct CellData {
    text: String,
    sort_num: Option<f64>,
    heat: Option<(f32, [f32; 5])>,
    icon: Option<String>,
}

impl CellData {
    fn text(t: impl Into<String>) -> Self {
        Self {
            text: t.into(),
            ..Default::default()
        }
    }

    fn num(t: impl Into<String>, v: f64) -> Self {
        Self {
            text: t.into(),
            sort_num: Some(v),
            ..Default::default()
        }
    }

    fn heat(mut self, v: f32, steps: [f32; 5]) -> Self {
        self.heat = Some((v, steps));
        self
    }

    fn icon(mut self, icon: Option<String>) -> Self {
        self.icon = icon;
        self
    }
}

pub struct RowData {
    key: String,
    cells: Vec<CellData>,
}

struct ColumnSpec {
    title: String,
    numeric: bool,
    expand: bool,
    width: i32,
}

fn col(title: &str, numeric: bool, expand: bool, width: i32) -> ColumnSpec {
    ColumnSpec {
        title: i18n(title),
        numeric,
        expand,
        width,
    }
}

type RowCell = Rc<RefCell<RowData>>;
type LiveCells = Rc<RefCell<HashMap<usize, (glib::WeakRef<gtk::Box>, RowCell, usize)>>>;

fn heat_target(widget: &gtk::Widget) -> gtk::Widget {
    let mut cur = widget.parent();
    for _ in 0..4 {
        let Some(w) = cur else { break };
        if w.css_name() == "cell" {
            return w;
        }
        cur = w.parent();
    }
    widget.clone()
}

fn apply_cell(row: &RowData, col: usize, cell_box: &gtk::Box) {
    let Some(img) = cell_box.first_child().and_downcast::<gtk::Image>() else {
        return;
    };
    let Some(label) = cell_box.last_child().and_downcast::<gtk::Label>() else {
        return;
    };
    let Some(data) = row.cells.get(col) else {
        return;
    };
    if label.label() != data.text {
        label.set_label(&data.text);
    }
    match &data.icon {
        Some(icon) if !icon.is_empty() => {
            img.set_icon_name(Some(icon));
            img.set_visible(true);
        }
        _ => img.set_visible(false),
    }

    const CLASSES: [&str; 6] = [
        "tm-heat-0",
        "tm-heat-1",
        "tm-heat-2",
        "tm-heat-3",
        "tm-heat-4",
        "tm-heat-5",
    ];
    let target = heat_target(cell_box.upcast_ref());
    let level = data
        .heat
        .map(|(v, steps)| steps.iter().filter(|&&s| v >= s).count());
    for (i, c) in CLASSES.iter().enumerate() {
        if Some(i) == level {
            target.add_css_class(c);
        } else {
            target.remove_css_class(c);
        }
    }
}

pub struct TablePage {
    pub root: gtk::Box,
    pub toolbar: gtk::Box,
    pub status: gtk::Label,
    view: gtk::ColumnView,
    store: gio::ListStore,
    selection: gtk::SingleSelection,
    live: LiveCells,
    rows: RefCell<HashMap<String, RowCell>>,
}

impl TablePage {
    fn new(columns: Vec<ColumnSpec>, sort_column: usize, descending: bool) -> Rc<Self> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        root.add_css_class("tm-table-page");

        let toolbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        toolbar.add_css_class("tm-toolbar");
        toolbar.set_margin_top(8);
        toolbar.set_margin_bottom(8);
        toolbar.set_margin_start(16);
        toolbar.set_margin_end(12);

        let status = gtk::Label::new(None);
        status.add_css_class("tm-status");
        status.set_hexpand(true);
        status.set_xalign(0.);
        status.set_ellipsize(gtk::pango::EllipsizeMode::End);
        toolbar.append(&status);
        root.append(&toolbar);

        let store = gio::ListStore::new::<glib::BoxedAnyObject>();
        let view = gtk::ColumnView::new(None::<gtk::SingleSelection>);
        view.set_show_row_separators(false);
        view.set_show_column_separators(false);
        view.set_reorderable(true);
        view.add_css_class("rich-list");

        let live: LiveCells = Rc::new(RefCell::new(HashMap::new()));
        let mut first_sort_col = None;

        for (idx, spec) in columns.iter().enumerate() {
            let factory = gtk::SignalListItemFactory::new();
            let numeric = spec.numeric;
            factory.connect_setup(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let b = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                let img = gtk::Image::new();
                img.set_pixel_size(16);
                img.set_visible(false);
                let label = gtk::Label::new(None);
                label.set_ellipsize(gtk::pango::EllipsizeMode::End);
                label.set_hexpand(true);
                label.set_xalign(if numeric { 1. } else { 0. });
                b.append(&img);
                b.append(&label);
                item.set_child(Some(&b));
            });

            let live_bind = live.clone();
            factory.connect_bind(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                let Some(obj) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
                    return;
                };
                let Some(b) = item.child().and_downcast::<gtk::Box>() else {
                    return;
                };
                let row: RowCell = obj.borrow::<RowCell>().clone();
                apply_cell(&row.borrow(), idx, &b);
                live_bind
                    .borrow_mut()
                    .insert(b.as_ptr() as usize, (b.downgrade(), row, idx));
            });

            let live_unbind = live.clone();
            factory.connect_unbind(move |_, item| {
                let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
                    return;
                };
                if let Some(b) = item.child().and_downcast::<gtk::Box>() {
                    live_unbind.borrow_mut().remove(&(b.as_ptr() as usize));
                }
            });

            let column = gtk::ColumnViewColumn::new(Some(&spec.title), Some(factory));
            column.set_resizable(true);
            column.set_expand(spec.expand);
            if spec.width > 0 {
                column.set_fixed_width(spec.width);
            }

            let sorter = gtk::CustomSorter::new(move |a, b| {
                let (Some(a), Some(b)) = (
                    a.downcast_ref::<glib::BoxedAnyObject>(),
                    b.downcast_ref::<glib::BoxedAnyObject>(),
                ) else {
                    return gtk::Ordering::Equal;
                };
                let a = a.borrow::<RowCell>();
                let b = b.borrow::<RowCell>();
                let (a, b) = (a.borrow(), b.borrow());
                let (Some(ca), Some(cb)) = (a.cells.get(idx), b.cells.get(idx)) else {
                    return gtk::Ordering::Equal;
                };
                let ord = match (ca.sort_num, cb.sort_num) {
                    // total_cmp: a NaN reading must not break the sort's ordering contract
                    (Some(x), Some(y)) => x.total_cmp(&y),
                    _ => ca.text.to_lowercase().cmp(&cb.text.to_lowercase()),
                };
                ord.then_with(|| a.key.cmp(&b.key)).into()
            });
            column.set_sorter(Some(&sorter));
            view.append_column(&column);
            if idx == sort_column {
                first_sort_col = Some(column);
            }
        }

        let sort_model = gtk::SortListModel::new(Some(store.clone()), view.sorter());
        let selection = gtk::SingleSelection::new(Some(sort_model));
        selection.set_autoselect(false);
        selection.set_can_unselect(true);
        view.set_model(Some(&selection));
        if let Some(c) = first_sort_col {
            view.sort_by_column(
                Some(&c),
                if descending {
                    gtk::SortType::Descending
                } else {
                    gtk::SortType::Ascending
                },
            );
        }

        let scrolled = gtk::ScrolledWindow::new();
        scrolled.set_hscrollbar_policy(gtk::PolicyType::Automatic);
        scrolled.set_vexpand(true);
        scrolled.set_hexpand(true);
        scrolled.set_child(Some(&view));
        let frame = gtk::Frame::new(None);
        frame.set_child(Some(&scrolled));
        root.append(&frame);

        Rc::new(Self {
            root,
            toolbar,
            status,
            view,
            store,
            selection,
            live,
            rows: RefCell::new(HashMap::new()),
        })
    }

    fn add_button(&self, icon: &str, label: &str) -> gtk::Button {
        let content = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        content.append(&gtk::Image::from_icon_name(icon));
        content.append(&gtk::Label::new(Some(&i18n(label))));
        let button = gtk::Button::new();
        button.set_child(Some(&content));
        button.add_css_class("flat");
        self.toolbar.append(&button);
        button
    }

    fn selected_key(&self) -> Option<String> {
        let obj = self
            .selection
            .selected_item()
            .and_downcast::<glib::BoxedAnyObject>()?;
        let row = obj.borrow::<RowCell>();
        let key = row.borrow().key.clone();
        Some(key)
    }

    fn set_rows(&self, rows: Vec<RowData>) {
        let mut seen = HashSet::with_capacity(rows.len());
        {
            let mut known = self.rows.borrow_mut();
            let mut fresh = Vec::new();
            for r in rows {
                seen.insert(r.key.clone());
                match known.get(&r.key) {
                    Some(existing) => existing.borrow_mut().cells = r.cells,
                    None => {
                        let key = r.key.clone();
                        let rc: RowCell = Rc::new(RefCell::new(r));
                        known.insert(key, rc.clone());
                        fresh.push(glib::BoxedAnyObject::new(rc));
                    }
                }
            }

            let mut i = self.store.n_items();
            while i > 0 {
                i -= 1;
                let Some(obj) = self.store.item(i).and_downcast::<glib::BoxedAnyObject>() else {
                    continue;
                };
                let key = obj.borrow::<RowCell>().borrow().key.clone();
                if !seen.contains(&key) {
                    self.store.remove(i);
                    known.remove(&key);
                }
            }
            if !fresh.is_empty() {
                self.store.extend_from_slice(&fresh);
            }
        }

        for (b, row, col) in self.live.borrow().values() {
            if let Some(b) = b.upgrade() {
                apply_cell(&row.borrow(), *col, &b);
            }
        }

        if let Some(sorter) = self.view.sorter() {
            sorter.changed(gtk::SorterChange::Different);
        }
    }
}

fn human(value: f32, kind: DataType) -> String {
    crate::to_human_readable_nice(value, &kind)
}

fn per_sec(value: f32, kind: DataType) -> String {
    crate::to_human_readable_nice(value, &kind)
}

fn percent(v: f32) -> String {
    if v > 0. && v < 0.5 {
        "0.1%".to_string()
    } else {
        format!("{:.0}%", v)
    }
}

fn state_name(state: i32) -> String {
    i18n(match state {
        0 => "Running",
        1 => "Sleeping",
        2 => "Waiting",
        3 => "Zombie",
        4 => "Suspended",
        5 => "Tracing",
        6 => "Dead",
        7 => "Wake kill",
        8 => "Waking",
        9 => "Parked",
        _ => "Unknown",
    })
}

// ---------------------------------------------------------------------------------------------
// Details: a flat list of every process, like Windows' Details tab
// ---------------------------------------------------------------------------------------------

pub struct DetailsPage {
    pub table: Rc<TablePage>,
}

impl DetailsPage {
    pub fn new() -> Self {
        let table = TablePage::new(
            vec![
                col("Name", false, false, 220),
                col("PID", true, false, 80),
                col("Status", false, false, 100),
                col("User name", false, false, 110),
                col("CPU", true, false, 70),
                col("Memory", true, false, 100),
                col("Threads", true, false, 80),
                col("Command line", false, true, 0),
            ],
            4,
            true,
        );

        let end_task = table.add_button("process-stop-symbolic", "End task");
        let weak = Rc::downgrade(&table);
        end_task.connect_clicked(move |_| {
            let Some(table) = weak.upgrade() else { return };
            let Some(pid) = table.selected_key().and_then(|k| k.parse::<u32>().ok()) else {
                return;
            };
            if let Ok(client) = crate::app!().sys_info() {
                client.terminate_processes(vec![pid]);
            }
        });

        Self { table }
    }

    pub fn update(&self, readings: &Readings) {
        let rows = readings
            .running_processes
            .values()
            .map(|p| {
                let u = &p.usage_stats;
                let user = p.user.clone().unwrap_or_default();
                RowData {
                    key: p.pid.to_string(),
                    cells: vec![
                        CellData::text(p.name.clone()),
                        CellData::num(p.pid.to_string(), p.pid as f64),
                        CellData::text(state_name(p.state)),
                        CellData::text(user),
                        CellData::num(percent(u.cpu_usage), u.cpu_usage as f64)
                            .heat(u.cpu_usage, CPU_HEAT),
                        CellData::num(
                            human(u.memory_usage as f32, DataType::MemoryBytes),
                            u.memory_usage as f64,
                        )
                        .heat(u.memory_usage as f32, MEM_HEAT),
                        CellData::num(p.task_count.to_string(), p.task_count as f64),
                        CellData::text(p.cmd.join(" ")),
                    ],
                }
            })
            .collect();
        self.table.set_rows(rows);
        self.table.status.set_label(&format!(
            "{} {}",
            readings.running_processes.len(),
            i18n("processes")
        ));
    }
}

// ---------------------------------------------------------------------------------------------
// Users: resource use per user account
// ---------------------------------------------------------------------------------------------

pub struct UsersPage {
    pub table: Rc<TablePage>,
}

impl UsersPage {
    pub fn new() -> Self {
        let table = TablePage::new(
            vec![
                col("User", false, true, 0),
                col("Processes", true, false, 100),
                col("CPU", true, false, 90),
                col("Memory", true, false, 110),
                col("Disk", true, false, 110),
                col("Network", true, false, 110),
            ],
            2,
            true,
        );
        Self { table }
    }

    pub fn update(&self, readings: &Readings) {
        #[derive(Default)]
        struct Acc {
            uid: u32,
            procs: u32,
            cpu: f32,
            mem: f64,
            disk: f32,
            net: f32,
        }
        let mut users: HashMap<String, Acc> = HashMap::new();
        for p in readings.running_processes.values() {
            let name = p.user.clone().unwrap_or_else(|| i18n("Unknown"));
            let a = users.entry(name).or_default();
            a.uid = p.uid.unwrap_or(u32::MAX);
            a.procs += 1;
            a.cpu += p.usage_stats.cpu_usage;
            a.mem += p.usage_stats.memory_usage as f64;
            a.disk += p.usage_stats.disk_usage;
            a.net += p.usage_stats.network_usage;
        }
        let me = glib::user_name().to_string_lossy().to_string();
        let count = users.len();
        let rows = users
            .into_iter()
            .map(|(name, a)| {
                let label = if name == me {
                    format!("{name} ({})", i18n("you"))
                } else if a.uid == 0 {
                    format!("{name} ({})", i18n("system"))
                } else {
                    name.clone()
                };
                let icon = if a.uid >= 1000 && a.uid != u32::MAX && a.uid != 65534 {
                    "avatar-default-symbolic"
                } else {
                    "applications-system-symbolic"
                };
                RowData {
                    key: name,
                    cells: vec![
                        CellData::text(label).icon(Some(icon.to_string())),
                        CellData::num(a.procs.to_string(), a.procs as f64),
                        CellData::num(percent(a.cpu), a.cpu as f64).heat(a.cpu, CPU_HEAT),
                        CellData::num(human(a.mem as f32, DataType::MemoryBytes), a.mem)
                            .heat(a.mem as f32, MEM_HEAT),
                        CellData::num(
                            per_sec(a.disk, DataType::DriveBytesPerSecond),
                            a.disk as f64,
                        )
                        .heat(a.disk, DISK_HEAT),
                        CellData::num(
                            per_sec(a.net, DataType::NetworkBytesPerSecond),
                            a.net as f64,
                        )
                        .heat(a.net, NET_HEAT),
                    ],
                }
            })
            .collect();
        self.table.set_rows(rows);
        self.table
            .status
            .set_label(&format!("{count} {}", i18n("user accounts with running processes")));
    }
}

// ---------------------------------------------------------------------------------------------
// Startup apps: XDG autostart entries, with Enable / Disable
// ---------------------------------------------------------------------------------------------

struct StartupEntry {
    file_name: String,
    path: PathBuf,
    name: String,
    icon: Option<String>,
    command: String,
    enabled: bool,
    user: bool,
}

fn user_autostart_dir() -> PathBuf {
    glib::home_dir().join(".config").join("autostart")
}

fn system_autostart_dirs() -> Vec<PathBuf> {
    // inside the Flatpak sandbox the host's /etc is at /run/host/etc
    let mut dirs = vec![];
    for d in ["/run/host/etc/xdg/autostart", "/etc/xdg/autostart"] {
        let p = PathBuf::from(d);
        if p.is_dir() {
            dirs.push(p);
            break;
        }
    }
    dirs
}

fn shown_on_this_desktop(kf: &glib::KeyFile) -> bool {
    const G: &str = "Desktop Entry";
    let desktops: Vec<String> = std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_else(|_| "GNOME".into())
        .split(':')
        .map(|s| s.to_lowercase())
        .chain(["gnome".to_string()])
        .collect();
    if let Ok(only) = kf.string_list(G, "OnlyShowIn") {
        if !only
            .iter()
            .any(|d| desktops.contains(&d.to_string().to_lowercase()))
        {
            return false;
        }
    }
    if let Ok(not) = kf.string_list(G, "NotShowIn") {
        if not
            .iter()
            .any(|d| desktops.contains(&d.to_string().to_lowercase()))
        {
            return false;
        }
    }
    true
}

fn scan_startup() -> Vec<StartupEntry> {
    const G: &str = "Desktop Entry";
    let mut by_name: HashMap<String, StartupEntry> = HashMap::new();
    let mut sources: Vec<(PathBuf, bool)> =
        system_autostart_dirs().into_iter().map(|d| (d, false)).collect();
    sources.push((user_autostart_dir(), true));

    for (dir, user) in sources {
        let Ok(read) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.filter_map(|e| e.ok()) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("desktop") {
                continue;
            }
            let file_name = entry.file_name().to_string_lossy().to_string();
            let kf = glib::KeyFile::new();
            if kf
                .load_from_file(&path, glib::KeyFileFlags::NONE)
                .is_err()
            {
                continue;
            }
            if !shown_on_this_desktop(&kf) {
                by_name.remove(&file_name);
                continue;
            }
            let hidden = kf.boolean(G, "Hidden").unwrap_or(false);
            let gnome_enabled = kf.boolean(G, "X-GNOME-Autostart-enabled").unwrap_or(true);
            let name = kf
                .locale_string(G, "Name", None)
                .map(|s| s.to_string())
                .unwrap_or_else(|_| file_name.trim_end_matches(".desktop").to_string());
            let icon = kf.string(G, "Icon").ok().map(|s| s.to_string());
            let command = kf.string(G, "Exec").map(|s| s.to_string()).unwrap_or_default();
            // an entry in ~/.config/autostart overrides the system entry with the same file name
            by_name.insert(
                file_name.clone(),
                StartupEntry {
                    file_name,
                    path,
                    name,
                    icon,
                    command,
                    enabled: !hidden && gnome_enabled,
                    user,
                },
            );
        }
    }
    let mut v: Vec<_> = by_name.into_values().collect();
    v.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    v
}

fn set_startup_enabled(entry: &StartupEntry, enabled: bool) -> Result<(), String> {
    const G: &str = "Desktop Entry";
    let dir = user_autostart_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(&entry.file_name);
    let kf = glib::KeyFile::new();
    kf.load_from_file(
        &entry.path,
        glib::KeyFileFlags::KEEP_COMMENTS | glib::KeyFileFlags::KEEP_TRANSLATIONS,
    )
    .map_err(|e| e.to_string())?;
    kf.set_boolean(G, "X-GNOME-Autostart-enabled", enabled);
    if enabled {
        let _ = kf.remove_key(G, "Hidden");
    }
    kf.save_to_file(&target).map_err(|e| e.to_string())
}

pub struct StartupPage {
    pub table: Rc<TablePage>,
    entries: Rc<RefCell<Vec<StartupEntry>>>,
    ticks: Cell<u32>,
}

impl StartupPage {
    pub fn new() -> Rc<Self> {
        let table = TablePage::new(
            vec![
                col("Name", false, false, 260),
                col("Status", false, false, 110),
                col("Startup type", false, false, 130),
                col("Command", false, true, 0),
            ],
            0,
            false,
        );
        let page = Rc::new(Self {
            table: table.clone(),
            entries: Rc::new(RefCell::new(vec![])),
            ticks: Cell::new(0),
        });

        let enable = table.add_button("object-select-symbolic", "Enable");
        let disable = table.add_button("action-unavailable-symbolic", "Disable");
        for (button, value) in [(enable, true), (disable, false)] {
            let weak = Rc::downgrade(&page);
            button.connect_clicked(move |_| {
                let Some(page) = weak.upgrade() else { return };
                let Some(key) = page.table.selected_key() else {
                    return;
                };
                let result = page
                    .entries
                    .borrow()
                    .iter()
                    .find(|e| e.file_name == key)
                    .map(|e| set_startup_enabled(e, value));
                if let Some(Err(e)) = result {
                    page.table
                        .status
                        .set_label(&format!("{}: {e}", i18n("Could not change the startup entry")));
                }
                page.refresh();
            });
        }

        page.refresh();
        page
    }

    fn refresh(&self) {
        let entries = scan_startup();
        let enabled = entries.iter().filter(|e| e.enabled).count();
        let theme = gtk::gdk::Display::default().map(|d| gtk::IconTheme::for_display(&d));
        let rows = entries
            .iter()
            .map(|e| {
                let icon = e
                    .icon
                    .clone()
                    .filter(|i| theme.as_ref().map(|t| t.has_icon(i)).unwrap_or(false))
                    .or_else(|| Some("application-x-executable-symbolic".to_string()));
                RowData {
                    key: e.file_name.clone(),
                    cells: vec![
                        CellData::text(e.name.clone()).icon(icon),
                        CellData::text(if e.enabled {
                            i18n("Enabled")
                        } else {
                            i18n("Disabled")
                        }),
                        CellData::text(if e.user {
                            i18n("Your account")
                        } else {
                            i18n("System")
                        }),
                        CellData::text(e.command.clone()),
                    ],
                }
            })
            .collect();
        self.table.set_rows(rows);
        self.table.status.set_label(&format!(
            "{} {} · {} {}",
            entries.len(),
            i18n("startup apps"),
            enabled,
            i18n("enabled")
        ));
        self.entries.replace(entries);
    }

    pub fn update(&self) {
        // autostart entries rarely change: re-read every ~10 refreshes
        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        if t % 10 == 0 {
            self.refresh();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// App history: CPU time, network and disk data used per app, kept across restarts
// ---------------------------------------------------------------------------------------------

#[derive(Default, Clone)]
struct History {
    name: String,
    cpu_secs: f64,
    net_bytes: f64,
    disk_bytes: f64,
}

fn history_file() -> PathBuf {
    glib::user_data_dir().join("missioncenter").join("app-history.ini")
}

fn format_cpu_time(secs: f64) -> String {
    let s = secs.max(0.).round() as u64;
    format!("{}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

pub struct AppHistoryPage {
    pub table: Rc<TablePage>,
    apps: Rc<RefCell<HashMap<String, History>>>,
    since: Rc<Cell<i64>>,
    last: Cell<Option<Instant>>,
    ticks: Cell<u32>,
    cpu_count: f64,
}

impl AppHistoryPage {
    pub fn new() -> Rc<Self> {
        let table = TablePage::new(
            vec![
                col("Name", false, true, 0),
                col("CPU time", true, false, 120),
                col("Network", true, false, 120),
                col("Disk", true, false, 120),
            ],
            1,
            true,
        );

        let (apps, since) = Self::load();
        let page = Rc::new(Self {
            table: table.clone(),
            apps: Rc::new(RefCell::new(apps)),
            since: Rc::new(Cell::new(since)),
            last: Cell::new(None),
            ticks: Cell::new(0),
            cpu_count: std::thread::available_parallelism()
                .map(|n| n.get() as f64)
                .unwrap_or(1.),
        });

        let delete = table.add_button("user-trash-symbolic", "Delete usage history");
        let weak = Rc::downgrade(&page);
        delete.connect_clicked(move |_| {
            let Some(page) = weak.upgrade() else { return };
            page.apps.borrow_mut().clear();
            page.since.set(glib::real_time() / 1_000_000);
            page.save();
            page.render();
        });

        page.render();
        page
    }

    fn load() -> (HashMap<String, History>, i64) {
        let now = glib::real_time() / 1_000_000;
        let kf = glib::KeyFile::new();
        if kf
            .load_from_file(history_file(), glib::KeyFileFlags::NONE)
            .is_err()
        {
            return (HashMap::new(), now);
        }
        let since = kf.int64("meta", "since").unwrap_or(now);
        let mut apps = HashMap::new();
        for group in kf.groups().iter() {
            let group = group.to_string();
            if group == "meta" {
                continue;
            }
            apps.insert(
                group.clone(),
                History {
                    name: kf
                        .string(&group, "name")
                        .map(|s| s.to_string())
                        .unwrap_or_else(|_| group.clone()),
                    cpu_secs: kf.double(&group, "cpu_secs").unwrap_or(0.),
                    net_bytes: kf.double(&group, "net_bytes").unwrap_or(0.),
                    disk_bytes: kf.double(&group, "disk_bytes").unwrap_or(0.),
                },
            );
        }
        (apps, since)
    }

    fn save(&self) {
        let kf = glib::KeyFile::new();
        kf.set_int64("meta", "since", self.since.get());
        for (id, h) in self.apps.borrow().iter() {
            kf.set_string(id, "name", &h.name);
            kf.set_double(id, "cpu_secs", h.cpu_secs);
            kf.set_double(id, "net_bytes", h.net_bytes);
            kf.set_double(id, "disk_bytes", h.disk_bytes);
        }
        let path = history_file();
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = kf.save_to_file(path);
    }

    fn render(&self) {
        let rows = self
            .apps
            .borrow()
            .iter()
            .map(|(id, h)| RowData {
                key: id.clone(),
                cells: vec![
                    CellData::text(h.name.clone()).icon(Some(id.clone()).filter(|i| {
                        gtk::gdk::Display::default()
                            .map(|d| gtk::IconTheme::for_display(&d).has_icon(i))
                            .unwrap_or(false)
                    })),
                    CellData::num(format_cpu_time(h.cpu_secs), h.cpu_secs),
                    CellData::num(human(h.net_bytes as f32, DataType::NetworkBytes), h.net_bytes),
                    CellData::num(human(h.disk_bytes as f32, DataType::DriveBytes), h.disk_bytes),
                ],
            })
            .collect();
        self.table.set_rows(rows);
        let since = glib::DateTime::from_unix_local(self.since.get())
            .ok()
            .and_then(|d| d.format("%-d %B %Y, %H:%M").ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        self.table.status.set_label(&format!(
            "{} {since}",
            i18n("Resource usage since")
        ));
    }

    pub fn update(&self, readings: &Readings) {
        let now = Instant::now();
        let dt = match self.last.replace(Some(now)) {
            Some(prev) => now.duration_since(prev).as_secs_f64().min(10.),
            None => 0.,
        };
        if dt > 0. {
            let mut apps = self.apps.borrow_mut();
            for app in readings.running_apps.values() {
                let (mut cpu, mut net, mut disk) = (0f64, 0f64, 0f64);
                for pid in &app.pids {
                    if let Some(p) = readings.running_processes.get(pid) {
                        cpu += p.usage_stats.cpu_usage as f64;
                        net += p.usage_stats.network_usage as f64;
                        disk += p.usage_stats.disk_usage as f64;
                    }
                }
                let h = apps.entry(app.id.clone()).or_default();
                h.name = app.name.clone();
                // per-process CPU % is relative to the whole machine
                h.cpu_secs += cpu / 100. * self.cpu_count * dt;
                h.net_bytes += net * dt;
                h.disk_bytes += disk * dt;
            }
        }

        let t = self.ticks.get().wrapping_add(1);
        self.ticks.set(t);
        if t % 2 == 0 {
            self.render();
        }
        if t % 30 == 0 {
            self.save();
        }
    }
}

impl Drop for AppHistoryPage {
    fn drop(&mut self) {
        self.save();
    }
}

/// All four pages, owned by the window.
pub struct ExtraPages {
    pub history: Rc<AppHistoryPage>,
    pub startup: Rc<StartupPage>,
    pub users: UsersPage,
    pub details: DetailsPage,
}

impl ExtraPages {
    pub fn new() -> Self {
        Self {
            history: AppHistoryPage::new(),
            startup: StartupPage::new(),
            users: UsersPage::new(),
            details: DetailsPage::new(),
        }
    }

    pub fn update(&self, readings: &Readings, visible_page: &str) {
        // App history always accumulates; the others only refresh when they are on screen
        self.history.update(readings);
        match visible_page {
            "users-page" => self.users.update(readings),
            "details-page" => self.details.update(readings),
            "startup-page" => self.startup.update(),
            _ => {}
        }
    }
}
