use super::{Action, named_action, startup_error};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender};
use std::time::Duration;
use zbus::blocking::{Proxy, connection::Builder};
use zbus::zvariant::{ObjectPath, Value};

const ITEM: &str = "/StatusNotifierItem";
const MENU: &str = "/Menu";
const MENU_LABELS: [(i32, &str); 3] = [
    (1, "Открыть DiskReview"),
    (2, "Проверить сейчас"),
    (3, "Выход"),
];

struct Item(Sender<Action>);

#[zbus::interface(name = "org.kde.StatusNotifierItem")]
impl Item {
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
    #[zbus(property)]
    fn item_is_menu(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn menu(&self) -> ObjectPath<'static> {
        ObjectPath::try_from(MENU).unwrap()
    }

    fn activate(&self, _x: i32, _y: i32) {
        let _ = self.0.send(Action::Open);
    }

    fn context_menu(&self, _x: i32, _y: i32) {
        // Hosts supporting DBusMenu display the Menu property directly.
        // Other hosts can still reopen the application on a secondary click.
        let _ = self.0.send(Action::Open);
    }
}

type Properties = HashMap<&'static str, Value<'static>>;
type Layout = (i32, Properties, Vec<Value<'static>>);

fn menu_properties(id: i32) -> Properties {
    if id == 0 {
        return HashMap::from([("children-display", Value::from("submenu"))]);
    }
    MENU_LABELS
        .iter()
        .find(|&&(item, _)| item == id)
        .map_or_else(HashMap::new, |&(_, label)| {
            HashMap::from([("label", Value::from(diskreview_core::i18n::text(label)))])
        })
}

struct Menu(Sender<Action>);

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Menu {
    #[zbus(property)]
    fn version(&self) -> u32 {
        4
    }

    #[zbus(out_args("revision", "layout"))]
    fn get_layout(
        &self,
        parent_id: i32,
        recursion_depth: i32,
        _property_names: Vec<String>,
    ) -> (u32, Layout) {
        let children = if parent_id == 0 && recursion_depth != 0 {
            MENU_LABELS
                .iter()
                .map(|&(id, _)| Value::new((id, menu_properties(id), Vec::<Value<'static>>::new())))
                .collect()
        } else {
            Vec::new()
        };
        (1, (parent_id, menu_properties(parent_id), children))
    }

    fn get_group_properties(
        &self,
        ids: Vec<i32>,
        _property_names: Vec<String>,
    ) -> Vec<(i32, Properties)> {
        ids.into_iter()
            .map(|id| (id, menu_properties(id)))
            .collect()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn event(&self, id: i32, event_id: &str, _data: Value<'_>, _timestamp: u32) {
        if event_id == "clicked"
            && let Some(action) = named_action(id)
        {
            let _ = self.0.send(action);
        }
    }
}

pub(super) fn run(actions: Sender<Action>, stop: Receiver<()>) -> io::Result<()> {
    let conn = Builder::session()
        .and_then(|b| b.method_timeout(Duration::from_secs(3)).build())
        .map_err(io::Error::other)?;
    conn.object_server()
        .at(ITEM, Item(actions.clone()))
        .map_err(io::Error::other)?;
    conn.object_server()
        .at(MENU, Menu(actions.clone()))
        .map_err(io::Error::other)?;
    let watcher = Proxy::new(
        &conn,
        "org.kde.StatusNotifierWatcher",
        "/StatusNotifierWatcher",
        "org.kde.StatusNotifierWatcher",
    )
    .map_err(io::Error::other)?;
    let name = conn.unique_name().ok_or_else(startup_error)?;
    watcher
        .call::<_, _, ()>("RegisterStatusNotifierItem", &(name.as_str(),))
        .map_err(io::Error::other)?;
    if !watcher
        .get_property::<bool>("IsStatusNotifierHostRegistered")
        .map_err(io::Error::other)?
    {
        return Err(startup_error());
    }
    let _ = actions.send(Action::Ready);
    while matches!(
        stop.recv_timeout(Duration::from_secs(3)),
        Err(RecvTimeoutError::Timeout)
    ) {
        if !watcher
            .get_property::<bool>("IsStatusNotifierHostRegistered")
            .unwrap_or(false)
        {
            return Err(startup_error());
        }
    }
    Ok(())
}

const MANAGED: &str = "X-DiskReview-Managed=true";

fn desktop_entry(exe: &Path) -> io::Result<String> {
    let path = exe
        .to_str()
        .filter(|text| exe.is_absolute() && !text.chars().any(char::is_control))
        .ok_or_else(startup_error)?;
    let mut quoting = String::new();
    for ch in path.chars() {
        match ch {
            '%' => quoting.push_str("%%"),
            '\\' => quoting.push_str("\\\\\\\\"),
            '"' | '$' | '`' => {
                quoting.push_str("\\\\");
                quoting.push(ch);
            }
            _ => quoting.push(ch),
        }
    }
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=DiskReview\nExec=\"{quoting}\" --start-minimized\nTerminal=false\n{MANAGED}\n"
    ))
}

fn autostart_directory() -> io::Result<PathBuf> {
    let base = directories::BaseDirs::new().ok_or_else(startup_error)?;
    let directory = base.config_dir().join("autostart");
    if !directory.is_absolute()
        || !directory.starts_with(base.home_dir())
        || directory == base.home_dir()
        || directory
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err(startup_error());
    }
    let ancestors: Vec<_> = directory.ancestors().collect();
    for ancestor in ancestors.into_iter().rev() {
        match ancestor.symlink_metadata() {
            Ok(meta) if meta.is_dir() && !meta.file_type().is_symlink() => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(startup_error()),
        }
    }
    Ok(directory)
}

pub(super) fn configure_startup(exe: &Path, enabled: bool) -> io::Result<()> {
    let dir = autostart_directory()?;
    let file = dir.join("org.diskreview.DiskReview-background.desktop");
    match file.symlink_metadata() {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() && meta.len() <= 4096 => {
            if !fs::read_to_string(&file)?
                .lines()
                .any(|line| line == MANAGED)
            {
                return Err(startup_error());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound && !enabled => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        _ => return Err(startup_error()),
    }
    if !enabled {
        return fs::remove_file(file);
    }
    let body = desktop_entry(exe)?;
    fs::create_dir_all(&dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    temp.write_all(body.as_bytes())?;
    temp.as_file().sync_all()?;
    temp.persist(file).map_err(io::Error::other)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn desktop_entry_quotes_arguments_and_rejects_newlines() {
        let entry = desktop_entry(Path::new("/home/me/Tests 100%/diskreview")).unwrap();
        assert!(entry.contains("Exec=\"/home/me/Tests 100%%/diskreview\" --start-minimized"));
        assert!(desktop_entry(Path::new("/home/me/\n[Desktop Entry]")).is_err());
    }

    #[test]
    fn menu_returns_only_the_three_registered_actions() {
        let (send, _) = std::sync::mpsc::channel();
        let (_, (_, _, children)) = Menu(send).get_layout(0, 1, Vec::new());
        assert_eq!(children.len(), 3);
    }
}
