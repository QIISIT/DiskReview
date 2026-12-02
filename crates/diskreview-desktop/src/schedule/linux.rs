use diskreview_core::state::Schedule;
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::time::Duration;
use zbus::blocking::{Proxy, connection::Builder};
use zbus::zvariant::Value;

const TIMER: &str = "diskreview-scan.timer";
const SERVICE: &str = "diskreview-scan.service";

pub(super) fn configure(exe: &Path, schedule: Schedule) -> io::Result<()> {
    let base = directories::BaseDirs::new()
        .ok_or_else(|| io::Error::other(diskreview_core::i18n::text("Профиль недоступен.")))?;
    let directory = base.config_dir().join("systemd/user");
    if !schedule.enabled {
        if directory.join(TIMER).try_exists()? {
            systemctl(&["disable", "--now", TIMER])?;
        }
        return Ok(());
    }
    let (timer, service) = units(exe, schedule)?;
    fs::create_dir_all(&directory)?;
    for (name, text) in [(SERVICE, service), (TIMER, timer)] {
        let mut file = tempfile::NamedTempFile::new_in(&directory)?;
        file.write_all(text.as_bytes())?;
        file.persist(directory.join(name))?;
    }
    systemctl(&["daemon-reload"])?;
    systemctl(&["enable", TIMER])?;
    systemctl(&["restart", TIMER])
}

fn units(exe: &Path, schedule: Schedule) -> io::Result<(String, String)> {
    let path = exe.to_str().filter(|_| exe.is_absolute()).ok_or_else(|| {
        io::Error::other(diskreview_core::i18n::text(
            "Нужен абсолютный путь к DiskReview в UTF-8.",
        ))
    })?;
    if path.chars().any(char::is_control) {
        return Err(io::Error::other(diskreview_core::i18n::text(
            "Путь к программе содержит управляющие символы.",
        )));
    }
    let quoted = path
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    let date = if schedule.weekly {
        "Mon *-*-*"
    } else {
        "*-*-*"
    };
    let timer = format!(
        "[Unit]\nDescription=DiskReview scheduled scan\n\n[Timer]\nOnCalendar={date} {}:00\nAccuracySec=1min\n\n[Install]\nWantedBy=timers.target\n",
        schedule.time()
    );
    let service = format!(
        "[Unit]\nDescription=DiskReview read-only scan\n\n[Service]\nType=oneshot\nExecStart=:\"{quoted}\" --scheduled-scan\nTimeoutStartSec=10min\n"
    );
    Ok((timer, service))
}

fn systemctl(args: &[&str]) -> io::Result<()> {
    let mut child = Command::new("/usr/bin/systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .spawn()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(diskreview_core::i18n::text(
                    "systemd отклонил расписание пользователя.",
                )))
            };
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                diskreview_core::i18n::text("systemd не ответил."),
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct TrayItem(Sender<()>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl TrayItem {
    #[zbus(property)]
    fn id(&self) -> &str {
        "diskreview"
    }
    #[zbus(property)]
    fn title(&self) -> &str {
        "DiskReview"
    }
    #[zbus(property)]
    fn category(&self) -> &str {
        "ApplicationStatus"
    }
    #[zbus(property)]
    fn status(&self) -> &str {
        "Active"
    }
    #[zbus(property)]
    fn icon_name(&self) -> &str {
        "drive-harddisk"
    }
    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.0.send(());
    }
}

pub(super) fn notify(exe: &Path, message: &str, plan: i64) -> io::Result<()> {
    let connection = Builder::session()
        .and_then(|builder| builder.method_timeout(Duration::from_secs(5)).build())
        .map_err(io::Error::other)?;
    let (activate, click) = mpsc::channel();
    let tray = (|| -> zbus::Result<()> {
        connection
            .object_server()
            .at("/StatusNotifierItem", TrayItem(activate.clone()))?;
        let watcher = Proxy::new(
            &connection,
            "org.kde.StatusNotifierWatcher",
            "/StatusNotifierWatcher",
            "org.kde.StatusNotifierWatcher",
        )?;
        let service = connection.unique_name().ok_or(zbus::Error::Unsupported)?;
        watcher.call("RegisterStatusNotifierItem", &(service.as_str(),))
    })();
    let notification = Proxy::new(
        &connection,
        "org.freedesktop.Notifications",
        "/org/freedesktop/Notifications",
        "org.freedesktop.Notifications",
    )
    .map_err(io::Error::other)?;
    let actions = ["default", diskreview_core::i18n::text("Открыть результаты")];
    let hints: HashMap<&str, Value<'_>> = HashMap::new();
    let mut signals = notification
        .receive_signal("ActionInvoked")
        .map_err(io::Error::other)?;
    let id = notification.call::<_, _, u32>(
        "Notify",
        &(
            "DiskReview",
            0u32,
            "drive-harddisk",
            diskreview_core::i18n::text("Проверка DiskReview"),
            message,
            actions.as_slice(),
            hints,
            120_000i32,
        ),
    );
    if let Ok(id) = id {
        std::thread::scope(|scope| {
            // Closing this private D-Bus connection wakes the signal iterator.
            let signal_reader = scope.spawn(move || {
                if signals.any(|signal| {
                    signal
                        .body()
                        .deserialize::<(u32, String)>()
                        .is_ok_and(|(number, action)| number == id && action == "default")
                }) {
                    let _ = activate.send(());
                }
            });
            let clicked = click.recv_timeout(Duration::from_secs(120)).is_ok();
            let _ = notification.call::<_, _, ()>("CloseNotification", &(id,));
            let _ = connection.clone().close();
            let _ = signal_reader.join();
            if clicked {
                super::review(exe, plan)?;
            }
            Ok(())
        })
    } else if tray.is_ok() {
        if click.recv_timeout(Duration::from_secs(120)).is_ok() {
            super::review(exe, plan)?;
        }
        Ok(())
    } else {
        Err(io::Error::other(diskreview_core::i18n::text(
            "Рабочий стол не поддерживает уведомления DiskReview.",
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calendar_is_local_and_exec_path_is_one_argument() {
        let (timer, service) = units(
            Path::new("/home/demo/App \"10%$/diskreview"),
            Schedule::default(),
        )
        .unwrap();
        assert!(timer.contains("OnCalendar=*-*-* 18:00:00"));
        assert!(
            service.contains(r#"ExecStart=:"/home/demo/App \"10%%$/diskreview" --scheduled-scan"#)
        );
        assert!(units(Path::new("/home/demo/evil\n[Unit]"), Schedule::default()).is_err());
    }
}
