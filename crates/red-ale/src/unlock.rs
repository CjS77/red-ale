//! `red-ale unlock`: clear the lock a killed writer left on each book named. The work is `red_ale_service::unlock`'s;
//! this is the command line around it. It is a command, never an API method: only the person or supervisor running
//! red-ale can know that no program has the book open.

use std::path::PathBuf;

use anyhow::{Result, bail};
use clap::Args;
use red_ale_service::unlock::{Cleared, clear};

/// The books whose locks to clear.
#[derive(Debug, Args)]
pub struct UnlockArgs {
    /// A book, XML or SQLite, whose lock is cleared. An SQLite book is backed up beside itself first.
    #[arg(required = true, value_name = "BOOK")]
    books: Vec<PathBuf>,
}

/// Clear every book's lock, printing what each removed and why any was refused. A refusal does not stop the others;
/// the run fails once all are done when any was refused.
pub fn run(args: &UnlockArgs) -> Result<()> {
    let (removed, refused) = args
        .books
        .iter()
        .fold((0_usize, 0_usize), |(removed, refused), book| match clear(book) {
            Ok(Some(lock)) => {
                println!("{}", describe(&lock));
                (removed + 1, refused)
            }
            Ok(None) => (removed, refused),
            Err(e) => {
                eprintln!("red-ale: refused {}: {e}", book.display());
                (removed, refused + 1)
            }
        });
    if removed == 0 {
        println!("no locks to remove");
    }
    if refused > 0 {
        bail!("{refused} of {} books refused", args.books.len());
    }
    Ok(())
}

fn describe(lock: &Cleared) -> String {
    match lock {
        Cleared::LockFile(file) => format!("removed {}", file.display()),
        Cleared::LockRows { book, holders, backup } => {
            let held_by = holders
                .iter()
                .map(|h| format!("{} (process {})", h.hostname, h.pid))
                .collect::<Vec<_>>();
            let then = if held_by.is_empty() {
                "rolled back its journal".to_owned()
            } else {
                format!("removed its gnclock lock, held by {}", held_by.join(", "))
            };
            format!("backed up {} to {}, then {then}", book.display(), backup.display())
        }
    }
}
