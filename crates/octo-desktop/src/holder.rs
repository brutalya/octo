//! The program that holds the agents of the desktop app (`octo-holder`, next to the app).
use octo_core::held::Program;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::Result;
use std::path::Path;

const NAME: &str = "octo-holder";
/// Not the name in the bundle: an installer ends the programs that it is about to replace.
const COPY: &str = "octo-agents-";

/// The holder that comes with the app, ready to outlive it. `None` in a build without one: the
/// agents then end with the app.
pub fn program(data_dir: &Path) -> Option<Program> {
    let bundled = std::env::current_exe()
        .ok()?
        .with_file_name(format!("{NAME}{}", std::env::consts::EXE_SUFFIX));
    if !bundled.is_file() {
        return None;
    }
    keep_copy(&bundled, &data_dir.join("holder"))
        .inspect_err(|e| eprintln!("octo: agents will end with the app: {e}"))
        .ok()
}

/// Copies `bundled` to `dir`, where an update does not touch it: Windows cannot replace a
/// running program, and the files of an AppImage are gone when it is closed. Copies of other
/// versions are removed unless they are in use.
pub fn keep_copy(bundled: &Path, dir: &Path) -> Result<Program> {
    let bytes = std::fs::read(bundled)?;
    let mut hash = DefaultHasher::new();
    bytes.hash(&mut hash);
    let name = format!(
        "{COPY}{:016x}{}",
        hash.finish(),
        std::env::consts::EXE_SUFFIX
    );
    std::fs::create_dir_all(dir)?;
    let program = dir.join(&name);
    // Compared, not only looked for: a copy may have been cut short.
    if std::fs::read(&program).ok().as_deref() != Some(&bytes) {
        let part = dir.join(format!("{name}.part"));
        // with its permissions
        std::fs::copy(bundled, &part)?;
        std::fs::rename(&part, &program)?;
    }
    for old in std::fs::read_dir(dir)?.flatten() {
        let file = old.file_name();
        if file != *name && file.to_string_lossy().starts_with(COPY) {
            // Windows refuses while it runs; elsewhere a running program does not need its file.
            let _ = std::fs::remove_file(old.path());
        }
    }
    Ok(Program {
        program,
        args: Vec::new(),
    })
}
