# Task Manager for Linux

A Windows 11 Task Manager-style system monitor for Linux (GTK 4 / libadwaita).

![Performance](screenshots/performance.png)

## Features

- **Windows 11 layout:** full-width title bar, a navigation rail you can collapse, and a rounded content panel, with Win11 light and dark colors
- **Processes:** apps and background processes, with the Win11 heat map on CPU, memory, disk and network
- **Performance:** CPU, memory, disks, network and GPU, with the device list on the left and stats under the graphs
- **App history:** CPU time, network and disk data used by each app, kept across restarts
- **Startup apps:** everything that starts when you log in, with Enable and Disable
- **Users:** resource use for each account
- **Details:** a flat list of every process, with PID, status, owner, threads and command line, plus End task
- **Services:** systemd services with start, stop and restart

| Processes | Startup apps | Users |
|---|---|---|
| ![](screenshots/processes.png) | ![](screenshots/startup-apps.png) | ![](screenshots/users.png) |

| Details | App history | Services |
|---|---|---|
| ![](screenshots/details.png) | ![](screenshots/app-history.png) | ![](screenshots/services.png) |

## Build and install (Flatpak)

```bash
git clone https://github.com/StephenLovino/linux-task-manager.git
cd linux-task-manager
flatpak install flathub org.flatpak.Builder org.gnome.Sdk//50 org.gnome.Platform//50
flatpak run org.flatpak.Builder --user --install --force-clean build-dir flatpak/io.github.stephenlovino.TaskManager.json
flatpak run io.github.stephenlovino.TaskManager
```

The first build downloads about 1 GB of build tools and takes a while.

## Based on Mission Center

Task Manager is a fork of [Mission Center](https://gitlab.com/mission-center-devs/mission-center) 1.2.0
by the Mission Center Developers. Most of the system monitoring code, including the `magpie` data
collector, is theirs. The first commit in this repository is the unmodified Mission Center 1.2.0
source. Everything after it is a change made in this fork; see the git history for details.

Changes in this fork:

- Windows 11 Task Manager-style user interface
- New App history, Startup apps, Users and Details pages
- The data collector reports each process's owner
- Fix: some SATA SSDs report their remaining life in SMART attribute 231, which was shown as a temperature (for example 97 °C for 97% life left). Attribute 194 is used instead when 231 is clearly not a temperature.

This project is not affiliated with Microsoft or with the Mission Center project. "Windows" and
"Task Manager" refer only to the look this app imitates. The icon is original artwork.

## License

GPL-3.0-or-later, the same as Mission Center. See [COPYING](COPYING).
