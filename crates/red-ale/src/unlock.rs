//! `red-ale unlock`: clear the lock a killed writer left on a book, or on every book in a folder. The work is
//! `red_ale_service::unlock`'s; this is the command line around it. It is a command, never an API method: only the
//! person or supervisor running red-ale can know that no program has the book open.

use std::path::PathBuf;

use anyhow::Result;
use clap::Args;
use red_ale_service::unlock::{Cleared, clear};

/// The books whose locks to clear.
#[derive(Debug, Args)]
pub struct UnlockArgs {
    /// A book (XML or SQLite), whose lock is cleared, or a folder, where the lock of every book directly in it is.
    #[arg(required = true, value_name = "PATH")]
    paths: Vec<PathBuf>,
}

/// Clear each path's locks in turn, printing each one removed; the first failure stops.
pub fn run(args: &UnlockArgs) -> Result<()> {
    let mut removed = 0_usize;
    args.paths.iter().try_for_each(|path| {
        clear(path, &mut |lock| {
            removed += 1;
            println!("{}", describe(lock));
        })
    })?;
    if removed == 0 {
        println!("no locks to remove");
    }
    Ok(())
}

fn describe(lock: &Cleared) -> String {
    match lock {
        Cleared::LockFile(file) => format!("removed {}", file.display()),
        Cleared::LockRows { book, holders } => {
            let held_by = holders
                .iter()
                .map(|h| format!("{} (process {})", h.hostname, h.pid))
                .collect::<Vec<_>>()
                .join(", ");
            format!("removed the gnclock lock of {}, held by {held_by}", book.display())
        }
    }
}
