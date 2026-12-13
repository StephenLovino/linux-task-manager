/* src/apps.rs
 *
 * Copyright 2025 Mission Center Developers
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <http://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

use std::collections::HashMap;
use std::num::NonZero;
use std::path::PathBuf;

use freedesktop_icons::{default_theme_gtk, lookup};

use magpie_platform::apps::{App, Icon, IconKind};
use magpie_platform::processes::Process;
use magpie_platform::Mutex;

const APP_IGNORELIST: &[&str] = &[
    "guake-prefs",
    "org.codeberg.dnkl.foot-server",
    "org.codeberg.dnkl.footclient",
];

/// Task Manager: count every process an app started, like Windows does.
///
/// GNOME puts each launched app in its own `app-*.scope` cgroup. When the
/// matcher only finds a small helper of an app (Chrome and Electron apps whose
/// cgroup name points at a hidden desktop entry), add every other process of
/// that same launch scope to the app. Terminal shells live in `vte-spawn-*`
/// scopes and are left alone.
fn include_launch_scope(apps: &mut [App]) {
    use std::collections::HashSet;

    let mut claimed: HashSet<u32> = apps.iter().flat_map(|a| a.pids.iter().copied()).collect();
    let mut used_scopes: HashSet<String> = HashSet::new();

    for app in apps.iter_mut() {
        let mut scopes = Vec::new();
        for pid in &app.pids {
            if let Some(scope) = launch_scope_of(*pid) {
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }

        // Chromium-based apps move themselves from GNOME's launch scope
        // (app-gnome-<id>-<pid>.scope) into a scope of their own with the
        // same launch pid (app-<other id>-<pid>.scope). Follow them there.
        let mut siblings = Vec::new();
        for scope in &scopes {
            for sibling in sibling_scopes(scope) {
                if !scopes.contains(&sibling) && !siblings.contains(&sibling) {
                    siblings.push(sibling);
                }
            }
        }
        scopes.extend(siblings);

        for scope in scopes {
            if !used_scopes.insert(scope.clone()) {
                continue;
            }
            let mut pids = Vec::new();
            pids_in_cgroup(std::path::Path::new(&format!("/sys/fs/cgroup{scope}")), &mut pids);
            for pid in pids {
                if claimed.insert(pid) {
                    app.pids.push(pid);
                }
            }
        }
        app.pids.sort_unstable();
    }
}

fn launch_scope_of(pid: u32) -> Option<String> {
    let cgroup = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).ok()?;
    let path = cgroup.lines().find_map(|l| l.strip_prefix("0::"))?.trim();
    let name = path.rsplit('/').next()?;
    if path.contains("/app.slice/") && name.starts_with("app-") && name.ends_with(".scope") {
        Some(path.to_string())
    } else {
        None
    }
}

fn sibling_scopes(scope: &str) -> Vec<String> {
    let Some((parent, name)) = scope.rsplit_once('/') else {
        return Vec::new();
    };
    let Some(launch_pid) = name
        .strip_suffix(".scope")
        .and_then(|n| n.rsplit_once('-'))
        .map(|(_, pid)| pid)
        .filter(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
    else {
        return Vec::new();
    };
    let suffix = format!("-{launch_pid}.scope");

    let Ok(entries) = std::fs::read_dir(format!("/sys/fs/cgroup{parent}")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n != name && n.starts_with("app-") && n.ends_with(&suffix))
        .map(|n| format!("{parent}/{n}"))
        .collect()
}

fn pids_in_cgroup(dir: &std::path::Path, out: &mut Vec<u32>) {
    if let Ok(procs) = std::fs::read_to_string(dir.join("cgroup.procs")) {
        out.extend(procs.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
    }
    if let Ok(entries) = dir.read_dir() {
        for entry in entries.flatten() {
            if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                pids_in_cgroup(&entry.path(), out);
            }
        }
    }
}

struct ProcessNewType(Process);

impl app_rummage::Process for ProcessNewType {
    fn pid(&self) -> NonZero<u32> {
        NonZero::new(self.0.pid).expect("PID must never be zero")
    }

    fn executable_path(&self) -> Option<PathBuf> {
        if self.0.exe.is_empty() {
            None
        } else {
            Some(PathBuf::from(&self.0.exe))
        }
    }

    fn name(&self) -> &str {
        &self.0.name
    }

    fn cmdline(&self) -> &[String] {
        &self.0.cmd
    }
}

pub struct AppCache {
    apps: Vec<App>,
    cached_icons: HashMap<String, Icon>,
    unresolved_icons: HashMap<String, String>,
}

impl magpie_platform::apps::AppCache for AppCache {
    fn new() -> Self
    where
        Self: Sized,
    {
        Self {
            apps: Vec::new(),
            cached_icons: HashMap::new(),
            unresolved_icons: HashMap::new(),
        }
    }

    fn refresh(&mut self, processes: &Mutex<HashMap<u32, Process>>) {
        let start = std::time::Instant::now();

        let mut installed_apps = app_rummage::installed_apps();
        for app in APP_IGNORELIST {
            installed_apps.remove(*app);
        }

        let processes = processes
            .lock()
            .values()
            .map(|p| ProcessNewType(p.clone()))
            .collect::<Vec<_>>();

        let mut running_apps = app_rummage::running_apps(&installed_apps, &processes);

        for (running_app, _) in &running_apps {
            let Some(icon) = running_app.icon.as_ref() else {
                self.cached_icons
                    .insert(running_app.id.to_string(), Icon { icon: None });
                continue;
            };

            if !self.cached_icons.contains_key(running_app.id.as_ref())
                && !self.unresolved_icons.contains_key(running_app.id.as_ref())
            {
                self.unresolved_icons
                    .insert(running_app.id.to_string(), icon.to_string());
            }
        }

        self.apps = running_apps
            .drain(..)
            .map(|(app, mut pids)| App {
                id: app.id.as_ref().to_string(),
                name: app.name.as_ref().to_string(),
                command: app
                    .exec
                    .as_ref()
                    .map(|exec| exec.as_ref().to_string())
                    .unwrap_or(String::new()),
                pids: pids.drain(..).map(NonZero::<u32>::get).collect(),
            })
            .collect();

        include_launch_scope(&mut self.apps);

        log::debug!(
            "PERF: Refreshed process information in {:?}",
            start.elapsed()
        );

        if !self.unresolved_icons.is_empty() {
            self.refresh_icons();
        }
    }

    fn refresh_icons(&mut self) {
        let start = std::time::Instant::now();

        for (appid, icon) in self.unresolved_icons.drain() {
            // We can't access `/snap` when packaged as a Snap, we can go through the hostfs though.
            // So update the icon path to reflect this change.
            let icon = if crate::is_snap() && icon.starts_with("/snap") {
                format!("{}{}", "/var/lib/snapd/hostfs", icon)
            } else {
                icon.to_string()
            };

            let resolved_icon = if std::fs::exists(&icon).unwrap_or(false) {
                match std::fs::read(&icon) {
                    Ok(bytes) => Icon {
                        icon: Some(IconKind::Data(bytes)),
                    },
                    Err(e) => {
                        log::warn!("Failed to read icon {icon} for {appid} ({e})");
                        Icon {
                            icon: Some(IconKind::Id(icon)),
                        }
                    }
                }
            } else {
                let svgpath = lookup(&icon)
                    .force_svg()
                    .with_cache()
                    .with_size(64)
                    .with_theme(&default_theme_gtk().unwrap_or("hicolor".to_string()))
                    .find();

                let svgfile = svgpath.as_ref().and_then(|path| std::fs::read(path).ok());
                if let Some(bytes) = svgfile {
                    log::debug!("Using {:?} for {} ", svgpath, appid);

                    Icon {
                        icon: Some(IconKind::Data(bytes)),
                    }
                } else {
                    Icon {
                        icon: Some(IconKind::Id(icon)),
                    }
                }
            };

            self.cached_icons.insert(appid.to_string(), resolved_icon);
        }

        log::debug!("App Icon cache refreshed in {:?}", start.elapsed());
    }

    fn cached_entries(&self) -> &[App] {
        &self.apps
    }

    fn cached_icons(&self) -> HashMap<String, Icon> {
        self.cached_icons.clone()
    }
}
