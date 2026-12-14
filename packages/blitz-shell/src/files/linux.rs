//! PATCH(diaryx): Linux's (and the BSDs') pickers, for a file input and for
//! an app's Open and Save (`choose_paths`, `choose_save_path`): the
//! desktop's own, GNOME's, KDE's or whichever the desktop runs, through
//! the XDG desktop portal's FileChooser, its OpenFile and SaveFile
//! (<https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.FileChooser.html>),
//! spoken to over D-Bus by `dbus.rs`. It is the one a sandboxed app (a
//! Flatpak, a Snap) may use at all.
//!
//! - **Types**: `accept`'s extensions are offered as globs, in either case
//!   (GTK's globs are case-sensitive), its MIME types and groups as types.
//! - **Folder**: opens in the last folder used, attached to the window on
//!   X11 (`x11:` and its id); Wayland's needs the window exported through
//!   xdg-foreign, which winit does not do, so the picker is not attached
//!   there.
//! - **No portal** (a bare window manager): `zenity`, else `kdialog`, if
//!   one is installed; else the input hears a cancel, and an app why.

use std::io;
use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use blitz_traits::files::{Accept, FileRequest, SaveRequest};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use winit::window::Window;

use super::dbus::{Bus, Call, METHOD_RETURN, SIGNAL, Value};

pub(super) fn open(
    window: &Arc<dyn Window>,
    request: FileRequest,
    answer: super::PathsAnswer<Vec<PathBuf>>,
) -> bool {
    let parent = parent_window(&**window);
    let folder = request.folder.clone().or_else(super::last_folder);
    super::on_thread(
        move || match portal(&parent, &Ask::Open(&request), folder.as_ref()) {
            Ok(answer) => Ok(answer),
            Err(e) => fallback(&Ask::Open(&request), folder.as_ref(), e),
        },
        answer,
    )
}

pub(super) fn save(
    window: &Arc<dyn Window>,
    request: SaveRequest,
    answer: super::PathsAnswer<PathBuf>,
) -> bool {
    let parent = parent_window(&**window);
    let folder = request.folder.clone().or_else(super::last_folder);
    let first = |paths: Option<Vec<PathBuf>>| paths.and_then(|p| p.into_iter().next());
    super::on_thread(
        move || match portal(&parent, &Ask::Save(&request), folder.as_ref()) {
            Ok(answer) => Ok(first(answer)),
            Err(e) => fallback(&Ask::Save(&request), folder.as_ref(), e).map(first),
        },
        answer,
    )
}

/// What the picker is asked for: files (or a folder) to open, or where to
/// save one.
enum Ask<'a> {
    Open(&'a FileRequest),
    Save(&'a SaveRequest),
}

impl Ask<'_> {
    /// The request whose types the picker filters by.
    fn types(&self) -> FileRequest {
        match self {
            Ask::Open(r) => (*r).clone(),
            Ask::Save(r) => r.types(),
        }
    }

    fn directory(&self) -> bool {
        matches!(self, Ask::Open(r) if r.directory)
    }

    fn multiple(&self) -> bool {
        matches!(self, Ask::Open(r) if r.multiple && !r.directory)
    }

    /// What the picker's title says: the app's, else one for what it asks.
    fn title(&self) -> String {
        let (own, default) = match self {
            Ask::Open(r) if r.directory => (&r.title, "Choose a Folder"),
            Ask::Open(r) if r.multiple => (&r.title, "Choose Files"),
            Ask::Open(r) => (&r.title, "Choose a File"),
            Ask::Save(r) => (&r.title, "Save"),
        };
        own.clone().unwrap_or_else(|| default.into())
    }
}

/// The portal's name for the window the picker belongs to.
fn parent_window(window: &dyn Window) -> String {
    let Ok(handle) = window.window_handle() else {
        return String::new();
    };
    match handle.as_raw() {
        RawWindowHandle::Xlib(h) => format!("x11:{:x}", h.window),
        RawWindowHandle::Xcb(h) => format!("x11:{:x}", h.window.get()),
        _ => String::new(),
    }
}

/// `accept` as the portal's filter: one, named as `request` names it, of
/// globs and types. None when any file will do.
fn filter(request: &FileRequest) -> Option<Value> {
    if request.directory || request.extensions().is_empty() {
        return None;
    }
    let mut rules = Vec::new();
    for a in &request.accept {
        match a {
            Accept::Extension(e) => {
                for glob in globs(e) {
                    rules.push(Value::Struct(vec![Value::U32(0), Value::str(glob)]));
                }
            }
            Accept::Mime(m) => rules.push(Value::Struct(vec![Value::U32(1), Value::str(m)])),
            Accept::Group(g) => rules.push(Value::Struct(vec![
                Value::U32(1),
                Value::str(format!("{g}/*")),
            ])),
        }
    }
    Some(Value::Struct(vec![
        Value::str(request.filter_name()),
        Value::Array("(us)".into(), rules),
    ]))
}

/// An extension's globs: lowercase and uppercase, as files are named both
/// ways (`IMG_0001.JPG`).
fn globs(ext: &str) -> Vec<String> {
    let lower = format!("*.{}", ext.to_lowercase());
    let upper = format!("*.{}", ext.to_uppercase());
    if lower == upper {
        vec![lower]
    } else {
        vec![lower, upper]
    }
}

/// Ask the portal: its OpenFile or SaveFile. `Ok(None)` for a cancel; an
/// error where there is no portal to ask.
fn portal(parent: &str, ask: &Ask, folder: Option<&PathBuf>) -> io::Result<Option<Vec<PathBuf>>> {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    let mut bus = Bus::session()?;
    let token = format!(
        "blitz{}_{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let sender = bus.unique_name.trim_start_matches(':').replace('.', "_");
    let expected = format!("/org/freedesktop/portal/desktop/request/{sender}/{token}");
    // Listen before asking: the answer may come before the call returns.
    add_match(&mut bus, &expected)?;

    let mut options = vec![
        ("handle_token", Value::str(&token)),
        ("modal", Value::Bool(true)),
    ];
    if ask.multiple() {
        options.push(("multiple", Value::Bool(true)));
    }
    if ask.directory() {
        options.push(("directory", Value::Bool(true)));
    }
    if let Ask::Save(r) = ask {
        options.push(("current_name", Value::str(&r.name)));
    }
    if let Some(filter) = filter(&ask.types()) {
        options.push((
            "filters",
            Value::Array("(sa(us))".into(), vec![filter.clone()]),
        ));
        options.push(("current_filter", filter));
    }
    if let Some(folder) = folder {
        use std::os::unix::ffi::OsStrExt;
        let mut bytes: Vec<Value> = folder
            .as_os_str()
            .as_bytes()
            .iter()
            .map(|b| Value::Byte(*b))
            .collect();
        bytes.push(Value::Byte(0));
        options.push(("current_folder", Value::Array("y".into(), bytes)));
    }
    let reply = bus.call(&Call {
        destination: "org.freedesktop.portal.Desktop",
        path: "/org/freedesktop/portal/desktop",
        interface: "org.freedesktop.portal.FileChooser",
        member: match ask {
            Ask::Open(_) => "OpenFile",
            Ask::Save(_) => "SaveFile",
        },
        args: vec![
            Value::str(parent),
            Value::str(ask.title()),
            Value::dict(options),
        ],
    })?;
    // An older portal names the request its own way.
    let handle = reply
        .body
        .first()
        .and_then(Value::as_str)
        .unwrap_or(&expected)
        .to_string();
    if handle != expected {
        add_match(&mut bus, &handle)?;
    }
    loop {
        let m = bus.receive()?;
        let is_response = m.kind == SIGNAL
            && m.member.as_deref() == Some("Response")
            && m.path
                .as_deref()
                .is_some_and(|p| p == expected || p == handle);
        if !is_response {
            continue;
        }
        // 0 chosen, 1 cancelled, 2 ended some other way.
        if m.body.first().and_then(Value::as_u32) != Some(0) {
            return Ok(None);
        }
        let uris = m
            .body
            .get(1)
            .and_then(|r| r.get("uris"))
            .map(|u| {
                u.items()
                    .iter()
                    .filter_map(Value::as_str)
                    .filter_map(path_of)
                    .collect()
            })
            .unwrap_or_default();
        return Ok(Some(uris));
    }
}

fn add_match(bus: &mut Bus, path: &str) -> io::Result<()> {
    let rule = format!(
        "type='signal',interface='org.freedesktop.portal.Request',member='Response',path='{path}'"
    );
    let m = bus.call(&Call {
        destination: "org.freedesktop.DBus",
        path: "/org/freedesktop/DBus",
        interface: "org.freedesktop.DBus",
        member: "AddMatch",
        args: vec![Value::str(rule)],
    })?;
    debug_assert_eq!(m.kind, METHOD_RETURN);
    Ok(())
}

/// A `file://` URI's path, its escapes undone.
fn path_of(uri: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStringExt;
    let rest = uri.strip_prefix("file://")?;
    // `file://host/path`: only this machine's.
    let path = match rest.find('/') {
        Some(0) => rest,
        Some(i) if &rest[..i] == "localhost" => &rest[i..],
        _ => return None,
    };
    let out = super::dbus::percent_decode(path);
    Some(PathBuf::from(std::ffi::OsString::from_vec(out)))
}

/// With no portal: zenity, else kdialog. `Ok(None)` for a cancel; where
/// neither could be run, why there was no picker (`portal`, the portal's
/// error, first).
fn fallback(
    ask: &Ask,
    folder: Option<&PathBuf>,
    portal: io::Error,
) -> Result<Option<Vec<PathBuf>>, String> {
    zenity(ask, folder)
        .or_else(|| kdialog(ask, folder))
        .ok_or_else(|| {
            format!("no desktop portal to show a file picker ({portal}), and neither zenity nor kdialog is installed")
        })
}

/// The paths a dialog printed, one a line; `None` (inside) for a cancel;
/// `None` (outside) where it could not be run.
fn run(cmd: &mut Command) -> Option<Option<Vec<PathBuf>>> {
    let out = cmd.output().ok()?;
    if !out.status.success() {
        // Exit 1: cancelled.
        return Some(None);
    }
    let paths: Vec<PathBuf> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|l| !l.is_empty())
        .map(PathBuf::from)
        .collect();
    Some((!paths.is_empty()).then_some(paths))
}

fn zenity(ask: &Ask, folder: Option<&PathBuf>) -> Option<Option<Vec<PathBuf>>> {
    let mut cmd = Command::new("zenity");
    cmd.args(["--file-selection", "--separator=\n", "--title"]);
    cmd.arg(ask.title());
    if ask.directory() {
        cmd.arg("--directory");
    } else if ask.multiple() {
        cmd.arg("--multiple");
    }
    match ask {
        // The name suggested, in the folder; zenity asks before replacing.
        Ask::Save(r) => {
            cmd.arg("--save");
            let name = folder.map_or_else(|| PathBuf::from(&r.name), |f| f.join(&r.name));
            cmd.arg(format!("--filename={}", name.display()));
        }
        // A name in the folder, not the folder: given the folder itself,
        // zenity 4 (GTK 4) opens its parent with the folder selected.
        Ask::Open(_) => {
            if let Some(f) = folder {
                cmd.arg(format!("--filename={}", f.join("x").display()));
            }
        }
    }
    let types = ask.types();
    let exts = types.extensions();
    if !exts.is_empty() && !ask.directory() {
        let globs: Vec<String> = exts.iter().flat_map(|e| globs(e)).collect();
        cmd.arg(format!(
            "--file-filter={} | {}",
            types.filter_name(),
            globs.join(" ")
        ));
    }
    run(&mut cmd)
}

fn kdialog(ask: &Ask, folder: Option<&PathBuf>) -> Option<Option<Vec<PathBuf>>> {
    let mut cmd = Command::new("kdialog");
    cmd.arg("--title").arg(ask.title());
    let start = folder.map_or_else(|| PathBuf::from("."), PathBuf::clone);
    let types = ask.types();
    let exts = types.extensions();
    let filter = (!exts.is_empty()).then(|| {
        let globs: Vec<String> = exts.iter().flat_map(|e| globs(e)).collect();
        format!("{}|{}", globs.join(" "), types.filter_name())
    });
    match ask {
        Ask::Open(r) if r.directory => {
            cmd.arg("--getexistingdirectory").arg(&start);
        }
        Ask::Open(r) => {
            cmd.arg("--getopenfilename").arg(&start);
            cmd.args(filter);
            if r.multiple {
                cmd.args(["--multiple", "--separate-output"]);
            }
        }
        Ask::Save(r) => {
            cmd.arg("--getsavefilename").arg(start.join(&r.name));
            cmd.args(filter);
        }
    }
    run(&mut cmd)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The real portal, over a real session bus: run by hand, with a
    /// desktop for the portal to show its picker on, someone (or xdotool) to
    /// choose `$BLITZ_PICK_EXPECT` in it, and `--ignored`.
    #[test]
    #[ignore]
    fn the_portal_answers() {
        let expect = std::env::var("BLITZ_PICK_EXPECT").expect("BLITZ_PICK_EXPECT");
        let request = FileRequest::from_attributes(Some(".kdbx"), false, false);
        let folder = PathBuf::from(&expect).parent().map(PathBuf::from);
        let answer = portal("", &Ask::Open(&request), folder.as_ref()).expect("a portal to ask");
        assert_eq!(answer, Some(vec![PathBuf::from(expect)]));
    }

    /// The portal's save dialog, by hand as above: accept the name it
    /// suggests, `$BLITZ_PICK_EXPECT`.
    #[test]
    #[ignore]
    fn the_portal_saves() {
        let expect = PathBuf::from(std::env::var("BLITZ_PICK_EXPECT").expect("BLITZ_PICK_EXPECT"));
        let request = SaveRequest {
            name: expect.file_name().unwrap().to_string_lossy().into_owned(),
            accept: Accept::parse(".md"),
            ..SaveRequest::default()
        };
        let folder = expect.parent().map(PathBuf::from);
        let answer = portal("", &Ask::Save(&request), folder.as_ref()).expect("a portal to ask");
        assert_eq!(answer, Some(vec![expect]));
    }

    /// zenity, where there is no portal: by hand, as the portal's test.
    #[test]
    #[ignore]
    fn zenity_answers() {
        let expect = std::env::var("BLITZ_PICK_EXPECT").expect("BLITZ_PICK_EXPECT");
        let request = FileRequest::from_attributes(Some(".kdbx"), false, false);
        let folder = PathBuf::from(&expect).parent().map(PathBuf::from);
        let answer = zenity(&Ask::Open(&request), folder.as_ref()).flatten();
        assert_eq!(answer, Some(vec![PathBuf::from(expect)]));
    }

    #[test]
    fn a_uri_is_a_path() {
        assert_eq!(
            path_of("file:///home/a%20b/x.md"),
            Some(PathBuf::from("/home/a b/x.md"))
        );
        assert_eq!(
            path_of("file://localhost/tmp/y"),
            Some(PathBuf::from("/tmp/y"))
        );
        assert_eq!(path_of("file://elsewhere/tmp/y"), None);
        assert_eq!(path_of("https://example.com/"), None);
    }

    #[test]
    fn accept_is_the_portals_filter() {
        let r = FileRequest::from_attributes(Some(".kdbx,image/*"), false, false);
        let Some(Value::Struct(f)) = filter(&r) else {
            panic!()
        };
        assert_eq!(
            f[0].as_str(),
            Some(
                ".kdbx, .png, .jpg, .jpeg, .gif, .webp, .avif, .heic, .heif, .svg, .bmp, .ico, .tif, .tiff"
            )
        );
        let rules: Vec<String> = f[1]
            .items()
            .iter()
            .map(|r| match r {
                Value::Struct(v) => {
                    format!("{}:{}", v[0].as_u32().unwrap(), v[1].as_str().unwrap())
                }
                _ => unreachable!(),
            })
            .collect();
        assert_eq!(rules, ["0:*.kdbx", "0:*.KDBX", "1:image/*"]);
        assert!(filter(&FileRequest::default()).is_none());
    }
}
