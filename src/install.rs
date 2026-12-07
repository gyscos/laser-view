//! Installation of the thumbnailer: the MIME type of laser SVGs, the `.thumbnailer` entry that file
//! managers run, and for a system installation the binary itself.

use std::ffi::{OsStr, OsString};
use std::fmt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus};

/// MIME type definition of `*.laser.svg` files.
const MIME_PACKAGE: &str = include_str!("../data/laser-svg.xml");
const MIME_PACKAGE_NAME: &str = "laser-svg.xml";
const THUMBNAILER_NAME: &str = "laser-view.thumbnailer";
const MIME_TYPE: &str = "image/x-laser-svg";
/// Seconds a thumbnail may take before the file manager's command kills it.
const TIMEOUT_S: u32 = 30;

/// Where a system installation copies the binary, and its data directory: under `/usr`, where
/// GNOME's thumbnailer sandbox can read them, and in the default `XDG_DATA_DIRS`.
const SYSTEM_BINARY: &str = "/usr/local/bin/laser-view";
const SYSTEM_DATA: &str = "/usr/local/share";
/// Binary installed by a distribution package, which a system installation would shadow.
const PACKAGED_BINARY: &str = "/usr/bin/laser-view";
/// Name of the option added to the command run as root, which must then not ask for root again.
pub const ELEVATED_FLAG: &str = "elevated";
/// Permissions masked out of the files of a system installation, which every user must read
/// whatever the umask of the user who installed it.
const SYSTEM_UMASK: u32 = 0o022;
const BINARY_MODE: u32 = 0o755;
/// Commands that run a command as root, tried in order.
const SUDO_COMMANDS: [&str; 3] = ["sudo", "doas", "run0"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    /// For the current user, in `$XDG_DATA_HOME`, running the binary where it is.
    User,
    /// For all users, under `/usr/local`, with a copy of the binary.
    System,
}

/// The binary that the installed thumbnailer runs.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Binary {
    /// The binary where it already is.
    InPlace(PathBuf),
    /// A copy made by the installation, and removed with the installation's thumbnailer entry.
    Copied(PathBuf),
}

impl Binary {
    fn path(&self) -> &Path {
        match self {
            Self::InPlace(path) | Self::Copied(path) => path,
        }
    }
}

/// The files of an installation.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Target {
    binary: Binary,
    /// XDG data directory: `~/.local/share` or `/usr/local/share`.
    data: PathBuf,
}

impl Target {
    fn of(scope: Scope, exe: &Path) -> Result<Self, Error> {
        let binary = match scope {
            Scope::User => Binary::InPlace(exe.to_path_buf()),
            Scope::System => Binary::Copied(PathBuf::from(SYSTEM_BINARY)),
        };
        Ok(Self {
            binary,
            data: data_dir(scope)?,
        })
    }

    fn mime_dir(&self) -> PathBuf {
        self.data.join("mime")
    }

    fn mime_package(&self) -> PathBuf {
        self.mime_dir().join("packages").join(MIME_PACKAGE_NAME)
    }

    fn thumbnailer(&self) -> PathBuf {
        thumbnailer_in(&self.data)
    }
}

/// The thumbnailer entry in the XDG data directory `data`.
fn thumbnailer_in(data: &Path) -> PathBuf {
    data.join("thumbnailers").join(THUMBNAILER_NAME)
}

/// What an installation wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The binary the thumbnailer runs.
    pub binary: PathBuf,
    /// What happened to the copy of the binary, for a system installation.
    pub copy: Option<BinaryCopy>,
    pub files: Vec<PathBuf>,
}

/// What a system installation did with the binary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinaryCopy {
    Made,
    /// The binary running is the installed copy, which stays as it is.
    Unchanged,
}

/// What an uninstallation removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removed {
    pub files: Vec<PathBuf>,
}

#[derive(Debug)]
pub enum Error {
    /// Neither `$XDG_DATA_HOME` nor `$HOME` is set.
    NoHome,
    /// A distribution package already installs laser-view system-wide.
    Packaged,
    /// A user installation outside `/usr` while a system binary exists: sandboxed file managers
    /// would run the user's entry, and fail to run its binary.
    SystemBinary { system: PathBuf },
    /// A user installation run as root would leave root's files in the user's home.
    UserAsRoot,
    /// A path that a desktop entry, which is UTF-8, cannot name.
    NotUtf8 { path: PathBuf },
    /// A file that a system installation uses, which other users cannot read.
    Private { path: PathBuf },
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    /// `update-mime-database` could not run.
    MimeDatabaseStart {
        dir: PathBuf,
        source: std::io::Error,
    },
    /// `update-mime-database` failed.
    MimeDatabaseFailed { dir: PathBuf, status: ExitStatus },
    /// No command to run as root was found.
    NoSudo { command_line: String },
    /// The command run as root did not run as root.
    NotRoot,
    /// The command to run as root could not start.
    Sudo {
        program: OsString,
        source: std::io::Error,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoHome => write!(f, "neither XDG_DATA_HOME nor HOME is set"),
            Self::Packaged => write!(
                f,
                "{PACKAGED_BINARY} is installed by a package: use it, and \
                 `{PACKAGED_BINARY} --install` to set its thumbnail options"
            ),
            Self::SystemBinary { system } => write!(
                f,
                "{} is installed: run `{} --install` instead, so that sandboxed file managers \
                 (GNOME Files) can run the binary of your thumbnailer",
                system.display(),
                system.display()
            ),
            Self::UserAsRoot => write!(
                f,
                "running as root: install for your user without root, or for all users with \
                 --system"
            ),
            Self::NotUtf8 { path } => write!(f, "{}: not a UTF-8 path", path.display()),
            Self::Private { path } => write!(
                f,
                "other users cannot read {}: an installation for all users needs a file they \
                 can read, such as /usr/local/etc/laser-view/config.toml",
                path.display()
            ),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::MimeDatabaseStart { dir, source } => write!(
                f,
                "cannot run update-mime-database: {source}: install shared-mime-info, then run \
                 `update-mime-database {}`",
                dir.display()
            ),
            Self::MimeDatabaseFailed { dir, status } => {
                write!(f, "update-mime-database {} failed: {status}", dir.display())
            }
            Self::NoSudo { command_line } => write!(
                f,
                "this needs root, and none of {} was found: run `{command_line}` as root",
                SUDO_COMMANDS.join(", ")
            ),
            Self::NotRoot => write!(f, "the command run as root did not run as root"),
            Self::Sudo { program, source } => {
                write!(f, "cannot run {}: {source}", program.to_string_lossy())
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. }
            | Self::Sudo { source, .. }
            | Self::MimeDatabaseStart { source, .. } => Some(source),
            _ => None,
        }
    }
}

/// Installs the thumbnailer for `scope`, running the binary at `exe` (a copy of it for a system
/// installation) with the extra `options` before its size, input and output. The MIME database
/// then needs an update.
pub fn install(scope: Scope, exe: &Path, options: &[String]) -> Result<Installed, Error> {
    match scope {
        Scope::User => {
            check_not_root()?;
            if !is_under_usr(exe) {
                check_no_system_binary()?;
            }
        }
        Scope::System => {
            check_unpackaged()?;
            set_system_umask();
        }
    }
    let target = Target::of(scope, exe)?;
    write_files(&target, exe, options)
}

/// Checks that no distribution package installs laser-view system-wide, which a system
/// installation would shadow.
pub fn check_unpackaged() -> Result<(), Error> {
    if Path::new(PACKAGED_BINARY).exists() {
        return Err(Error::Packaged);
    }
    Ok(())
}

fn check_no_system_binary() -> Result<(), Error> {
    match [PACKAGED_BINARY, SYSTEM_BINARY]
        .into_iter()
        .find(|path| Path::new(path).exists())
    {
        Some(system) => Err(Error::SystemBinary {
            system: PathBuf::from(system),
        }),
        None => Ok(()),
    }
}

fn check_not_root() -> Result<(), Error> {
    if is_root() {
        return Err(Error::UserAsRoot);
    }
    Ok(())
}

fn set_system_umask() {
    rustix::process::umask(rustix::fs::Mode::from_raw_mode(SYSTEM_UMASK));
}

/// Removes what [`install()`] wrote for `scope`. The MIME database then needs an update.
pub fn uninstall(scope: Scope, exe: &Path) -> Result<Removed, Error> {
    match scope {
        Scope::User => check_not_root()?,
        Scope::System => set_system_umask(),
    }
    remove_files(&Target::of(scope, exe)?)
}

/// Updates the MIME database of `scope` from its packages, if it has any.
pub fn update_mime_database(scope: Scope) -> Result<(), Error> {
    let dir = data_dir(scope)?.join("mime");
    if !dir.join("packages").exists() {
        return Ok(());
    }
    let status = Command::new("update-mime-database")
        .arg(&dir)
        .status()
        .map_err(|source| Error::MimeDatabaseStart {
            dir: dir.clone(),
            source,
        })?;
    if !status.success() {
        return Err(Error::MimeDatabaseFailed { dir, status });
    }
    Ok(())
}

/// The XDG data directory of `scope`: `~/.local/share` or `/usr/local/share`.
fn data_dir(scope: Scope) -> Result<PathBuf, Error> {
    match scope {
        Scope::User => user_data_dir().ok_or(Error::NoHome),
        Scope::System => Ok(PathBuf::from(SYSTEM_DATA)),
    }
}

/// The user's thumbnailer entry, if there is one: it takes precedence over the system one.
pub fn user_thumbnailer() -> Option<PathBuf> {
    let path = thumbnailer_in(&user_data_dir()?);
    path.exists().then_some(path)
}

/// Checks that other users can read the file at `path`, which a system installation uses.
pub fn check_shared(path: &Path) -> Result<(), Error> {
    use std::os::unix::fs::PermissionsExt;

    const OTHERS_READ: u32 = 0o004;
    const OTHERS_SEARCH: u32 = 0o001;
    let mode = |path: &Path| {
        std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode())
            .map_err(io_error(path))
    };
    let is_shared = mode(path)? & OTHERS_READ != 0
        && path.ancestors().skip(1).try_fold(true, |shared, dir| {
            Ok::<_, Error>(shared && mode(dir)? & OTHERS_SEARCH != 0)
        })?;
    if !is_shared {
        return Err(Error::Private {
            path: path.to_path_buf(),
        });
    }
    Ok(())
}

/// Whether `path` lies under `/usr` once its links are resolved, where GNOME's thumbnailer
/// sandbox can read it.
pub fn is_under_usr(path: &Path) -> bool {
    std::fs::canonicalize(path).is_ok_and(|path| path.starts_with("/usr"))
}

fn write_files(target: &Target, exe: &Path, options: &[String]) -> Result<Installed, Error> {
    let mut files = Vec::new();
    let copy = match &target.binary {
        Binary::Copied(path) => {
            let copy = copy_binary(exe, path)?;
            if copy == BinaryCopy::Made {
                files.push(path.clone());
            }
            Some(copy)
        }
        Binary::InPlace(_) => None,
    };
    let binary = target.binary.path();
    let binary = binary.to_str().ok_or_else(|| Error::NotUtf8 {
        path: binary.to_path_buf(),
    })?;
    let mime_package = target.mime_package();
    write(&mime_package, MIME_PACKAGE)?;
    files.push(mime_package);
    let thumbnailer = target.thumbnailer();
    write(&thumbnailer, &thumbnailer_entry(binary, options))?;
    files.push(thumbnailer);
    Ok(Installed {
        binary: target.binary.path().to_path_buf(),
        copy,
        files,
    })
}

/// Removes the files of `target`. The copy of the binary goes only with the thumbnailer entry, so
/// that a binary installed otherwise (`cargo install --root /usr/local`) stays.
fn remove_files(target: &Target) -> Result<Removed, Error> {
    let mut files = Vec::new();
    remove(target.mime_package(), &mut files)?;
    let thumbnailer = target.thumbnailer();
    let is_installed = remove(thumbnailer, &mut files)?;
    if let (Binary::Copied(path), true) = (&target.binary, is_installed) {
        remove(path.clone(), &mut files)?;
    }
    Ok(Removed { files })
}

/// Removes the file at `path` and adds it to `removed`, if it exists. Returns whether it existed.
fn remove(path: PathBuf, removed: &mut Vec<PathBuf>) -> Result<bool, Error> {
    match std::fs::remove_file(&path) {
        Ok(()) => {
            removed.push(path);
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(io_error(&path)(source)),
    }
}

/// Copies the binary at `exe` to `path`, through a new temporary file so that a running copy is
/// not overwritten in place. Does nothing when `exe` is already at `path`.
fn copy_binary(exe: &Path, path: &Path) -> Result<BinaryCopy, Error> {
    use std::os::unix::fs::OpenOptionsExt;

    if path.exists() && same_file(exe, path).map_err(io_error(path))? {
        return Ok(BinaryCopy::Unchanged);
    }
    create_parent(path)?;
    let temporary = path.with_extension("new");
    match std::fs::remove_file(&temporary) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            return Err(io_error(&temporary)(error));
        }
        _ => {}
    }
    let mut source = std::fs::File::open(exe).map_err(io_error(exe))?;
    // Never follows a link planted at the temporary path.
    let mut copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(BINARY_MODE)
        .open(&temporary)
        .map_err(io_error(&temporary))?;
    std::io::copy(&mut source, &mut copy).map_err(io_error(&temporary))?;
    drop(copy);
    std::fs::rename(&temporary, path).map_err(io_error(path))?;
    Ok(BinaryCopy::Made)
}

/// The error of an I/O operation on `path`.
fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> Error {
    let path = path.to_path_buf();
    move |source| Error::Io { path, source }
}

/// Whether the file at `path` itself, not what a link there points to, is the file at `exe`.
fn same_file(exe: &Path, path: &Path) -> std::io::Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let exe = std::fs::metadata(exe)?;
    let path = std::fs::symlink_metadata(path)?;
    Ok(exe.dev() == path.dev() && exe.ino() == path.ino())
}

fn write(path: &Path, contents: &str) -> Result<(), Error> {
    create_parent(path)?;
    std::fs::write(path, contents).map_err(io_error(path))
}

fn create_parent(path: &Path) -> Result<(), Error> {
    let Some(parent) = path.parent() else {
        return Ok(());
    };
    std::fs::create_dir_all(parent).map_err(io_error(parent))
}

/// The `.thumbnailer` entry running `binary` with `options`.
fn thumbnailer_entry(binary: &str, options: &[String]) -> String {
    let mut exec = format!("timeout {TIMEOUT_S} {}", exec_argument(binary));
    for option in options {
        exec.push(' ');
        exec.push_str(&exec_argument(option));
    }
    exec.push_str(" --size %s %i %o");
    format!(
        "[Thumbnailer Entry]\nTryExec={}\nExec={}\nMimeType={MIME_TYPE};\n",
        escape_value(binary),
        escape_value(&exec)
    )
}

/// `argument` as one argument of the `Exec` key of a desktop entry: `%` doubled so that it is not
/// a field code, and quoted when it holds a reserved character.
fn exec_argument(argument: &str) -> String {
    const RESERVED: [char; 19] = [
        ' ', '\t', '\n', '"', '\'', '\\', '>', '<', '~', '|', '&', ';', '$', '*', '?', '#', '(',
        ')', '`',
    ];
    let argument = argument.replace('%', "%%");
    if !argument.contains(RESERVED) && !argument.is_empty() {
        return argument;
    }
    let mut quoted = String::from("\"");
    for character in argument.chars() {
        if matches!(character, '"' | '`' | '$' | '\\') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    quoted
}

/// `value` escaped as the value of a desktop entry key.
fn escape_value(value: &str) -> String {
    let mut escaped = String::new();
    for character in value.chars() {
        match character {
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\t' => escaped.push_str("\\t"),
            '\r' => escaped.push_str("\\r"),
            _ => escaped.push(character),
        }
    }
    escaped
}

fn user_data_dir() -> Option<PathBuf> {
    // The base directory specification says to ignore relative paths.
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/share")))
}

/// Whether this process runs as root.
pub fn is_root() -> bool {
    rustix::process::geteuid().is_root()
}

/// Runs `exe` with `arguments` and the [`ELEVATED_FLAG`] option as root, through `sudo` or else the first
/// of [`SUDO_COMMANDS`] found on the `PATH`.
pub fn run_as_root(
    sudo: Option<&OsStr>,
    exe: &Path,
    arguments: &[OsString],
) -> Result<ExitStatus, Error> {
    let program = match sudo {
        Some(program) => program.to_os_string(),
        None => find_sudo().ok_or_else(|| Error::NoSudo {
            command_line: command_line(exe.as_os_str(), arguments),
        })?,
    };
    eprintln!(
        "laser-view: running {} {}",
        program.to_string_lossy(),
        command_line(exe.as_os_str(), arguments)
    );
    Command::new(&program)
        .arg(exe)
        .args(arguments)
        .arg(format!("--{ELEVATED_FLAG}"))
        .status()
        .map_err(|source| Error::Sudo { program, source })
}

fn find_sudo() -> Option<OsString> {
    let path = std::env::var_os("PATH")?;
    SUDO_COMMANDS
        .iter()
        .find(|command| std::env::split_paths(&path).any(|dir| dir.join(command).is_file()))
        .map(OsString::from)
}

/// `program` and `arguments` as a shell command line, for messages.
fn command_line(program: &OsStr, arguments: &[OsString]) -> String {
    std::iter::once(program)
        .chain(arguments.iter().map(OsString::as_os_str))
        .map(|word| shell_word(&word.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ")
}

fn shell_word(word: &str) -> String {
    let is_plain = !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c));
    if is_plain {
        return word.to_string();
    }
    format!("'{}'", word.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh directory for one test, under the system temporary directory.
    fn test_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("laser-view-install-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn plain_arguments_are_left_alone() {
        assert_eq!(exec_argument("/usr/bin/laser-view"), "/usr/bin/laser-view");
        assert_eq!(exec_argument("--size"), "--size");
    }

    #[test]
    fn reserved_characters_are_quoted() {
        assert_eq!(
            exec_argument("--material-colour=#222226"),
            "\"--material-colour=#222226\""
        );
        assert_eq!(
            exec_argument("/home/a b/$x\"y`\\"),
            r#""/home/a b/\$x\"y\`\\""#
        );
        assert_eq!(exec_argument("50%"), "50%%");
        assert_eq!(exec_argument(""), "\"\"");
    }

    #[test]
    fn entry_runs_the_binary_with_its_options() {
        let entry = thumbnailer_entry(
            "/home/a b/.cargo/bin/laser-view",
            &["--edge-colour=#4a4a52".to_string()],
        );
        assert_eq!(
            entry,
            "[Thumbnailer Entry]\n\
             TryExec=/home/a b/.cargo/bin/laser-view\n\
             Exec=timeout 30 \"/home/a b/.cargo/bin/laser-view\" \"--edge-colour=#4a4a52\" \
             --size %s %i %o\n\
             MimeType=image/x-laser-svg;\n"
        );
    }

    #[test]
    fn backslashes_are_escaped_twice() {
        let entry = thumbnailer_entry("/opt/a\\b", &[]);
        assert!(entry.contains("TryExec=/opt/a\\\\b\n"), "{entry}");
        assert!(
            entry.contains("Exec=timeout 30 \"/opt/a\\\\\\\\b\""),
            "{entry}"
        );
    }

    #[test]
    fn user_installation_round_trip() {
        let dir = test_dir("user");
        let exe = dir.join("bin/laser-view");
        let target = Target {
            binary: Binary::InPlace(exe.clone()),
            data: dir.join("share"),
        };
        let installed = write_files(&target, &exe, &[]).unwrap();
        assert_eq!(installed.binary, exe);
        assert_eq!(
            installed.files,
            [
                dir.join("share/mime/packages/laser-svg.xml"),
                dir.join("share/thumbnailers/laser-view.thumbnailer"),
            ]
        );
        assert_eq!(
            std::fs::read_to_string(&installed.files[0]).unwrap(),
            MIME_PACKAGE
        );
        let removed = remove_files(&target).unwrap();
        assert_eq!(removed.files, installed.files);
        assert!(remove_files(&target).unwrap().files.is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn system_installation_copies_the_binary() {
        let dir = test_dir("system");
        let exe = dir.join("laser-view");
        std::fs::write(&exe, "binary").unwrap();
        let copy = dir.join("usr/local/bin/laser-view");
        let target = Target {
            binary: Binary::Copied(copy.clone()),
            data: dir.join("usr/local/share"),
        };
        let installed = write_files(&target, &exe, &[]).unwrap();
        assert_eq!(installed.binary, copy);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "binary");
        assert_eq!(installed.copy, Some(BinaryCopy::Made));
        // Installing again from the copy keeps it.
        let again = write_files(&target, &copy, &[]).unwrap();
        assert_eq!(again.copy, Some(BinaryCopy::Unchanged));
        assert!(!again.files.contains(&copy));
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "binary");
        let removed = remove_files(&target).unwrap();
        assert!(removed.files.contains(&copy));
        assert!(!copy.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn binaries_installed_otherwise_stay() {
        let dir = test_dir("other-binary");
        let binary = dir.join("usr/local/bin/laser-view");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, "binary").unwrap();
        let target = Target {
            binary: Binary::Copied(binary.clone()),
            data: dir.join("usr/local/share"),
        };
        assert!(remove_files(&target).unwrap().files.is_empty());
        assert!(binary.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn links_at_the_target_are_replaced_by_copies() {
        let dir = test_dir("link");
        let exe = dir.join("laser-view");
        std::fs::write(&exe, "binary").unwrap();
        let link = dir.join("bin/laser-view");
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&exe, &link).unwrap();
        assert_eq!(copy_binary(&exe, &link).unwrap(), BinaryCopy::Made);
        assert!(!std::fs::symlink_metadata(&link).unwrap().is_symlink());
        assert_eq!(copy_binary(&link, &link).unwrap(), BinaryCopy::Unchanged);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn private_files_are_not_shared() {
        use std::os::unix::fs::PermissionsExt;

        let dir = test_dir("shared");
        let file = dir.join("config.toml");
        std::fs::write(&file, "").unwrap();
        let set_mode = |path: &Path, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        set_mode(&dir, 0o755);
        set_mode(&file, 0o644);
        let is_shared = std::path::absolute(&file)
            .unwrap()
            .ancestors()
            .skip(1)
            .all(|dir| std::fs::metadata(dir).unwrap().permissions().mode() & 0o001 != 0);
        if is_shared {
            check_shared(&file).unwrap();
        }
        set_mode(&file, 0o600);
        assert!(matches!(check_shared(&file), Err(Error::Private { .. })));
        set_mode(&file, 0o644);
        set_mode(&dir, 0o700);
        assert!(matches!(check_shared(&file), Err(Error::Private { .. })));
        set_mode(&dir, 0o755);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn command_lines_quote_for_the_shell() {
        let arguments = [
            OsString::from("install"),
            OsString::from("--edge-colour=#123"),
        ];
        assert_eq!(
            command_line("/home/a b/laser-view".as_ref(), &arguments),
            "'/home/a b/laser-view' install '--edge-colour=#123'"
        );
    }
}
