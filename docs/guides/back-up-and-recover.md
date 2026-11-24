<!-- SPDX-License-Identifier: GFDL-1.1-no-invariants-or-later -->
---
id: guide/back-up-and-recover
title: Back up and recover a book
summary: Every save backs up the previous file; a .log journal records changes between saves, and book.replayJournal puts them back after a crash.
related: method/book.save, method/book.info, method/book.replayJournal, error/io-error, error/file-format, error/book-locked, concept/books-and-files
from: guide/ch_basics.docbook#basics-backup1
---
red-ale protects your book the way GnuCash does, with two safety nets. Each save first copies the old file to a
timestamped backup. Between saves, every change is also written to a `.log` journal beside the book. If a session ends
before you save, the journal still has the changes, and you can replay them onto the last saved file.

## Steps

1. **Save as usual** with [book.save](method/book.save). The result's `backup` is the path of the copy of the previous
   file (`book.gnucash` becomes `book.gnucash.<timestamp>.gnucash`), and `removed` lists old backups and journals that
   passed their retention. `red-ale exec --retention-days 30` sets how long they are kept (30 by default);
   `--keep-backups-forever` keeps them all.
2. **Find the journal.** [book.info](method/book.info) gives its path as `journal`: a file named
   `<book>.<timestamp>.log`, written while the book is open.
3. **After a crash**, open the last saved book (not a backup, unless you mean to go back in time) and call
   [book.replayJournal](method/book.replayJournal) with the journal's `path`. It creates, updates or deletes each
   transaction by GUID. `created`, `updated` and `deleted` list what it touched, and `notFound` lists records whose
   transaction was missing.
4. **Check and save.** Look at the result and at [book.info](method/book.info), then call
   [book.save](method/book.save) to keep the recovered work.
5. **To go back to an older state**, close the book and copy a backup over it, or open the backup directly. A backup is
   an ordinary book file.

Replay changes transactions only, not accounts. If a journal record needs an account the book no longer has, the replay
refuses that record unless you pass `skipInvalid: true`, which skips and lists it.

## A lock left by a crash

A killed program (a crash, a power cut, a stopped container) also leaves its lock behind, and every later open is
refused with [book-locked](error/book-locked). Clear it from the command line, never through the API, naming each book:

```
red-ale unlock /data/a.gnucash /data/b.gnucash
```

- An XML book's lock is the `.LCK` file beside it, and `unlock` deletes it. A book that was never saved has only its
  `.LCK`; name the book and that file is deleted too.
- An SQLite book's lock is the rows of its `gnclock` table. Before changing anything, `unlock` copies the book to a
  backup beside it, `<book>.<YYYYMMDDhhmmss>.gnucash`, named as a save names its backups. Then it deletes the rows. A
  program killed in the middle of a save also leaves a journal, `<book>-journal`; `unlock` copies it beside the backup
  as `<backup>-journal`, so the backup opens to the same state, then rolls it back, which returns the book to its last
  completed save. Nothing else in the file changes, and a book with no lock is left untouched, with no backup.

It prints each lock it removed, or `no locks to remove`. It tries every book named: a path that is not a book (a
folder, say) or an SQLite file in write-ahead-log mode is refused with the reason, the other books are still cleared,
and the command then exits 1. **Run it only when you know no program has the book open**, for example when the
machine or the container that runs red-ale has just started: clearing the lock of a book GnuCash or red-ale has open
lets two programs write it, and one can overwrite the other's work. red-ale never runs it on its own.

## Example

Saving after a change returns the path of the backup; replaying a journal that does not exist is refused cleanly.

```example fixture=reports/test-data
{"method": "account.create", "params": {"name": "Savings", "type": "BANK", "parent": "Root:Asset", "commodity": "USD"}}
{"result": "…"}
{"method": "book.save", "params": {}}
{"result": {"backup": "…", "removed": [], "compressed": false}}
{"method": "book.replayJournal", "params": {"path": "lost-session.log"}}
{"error": {"code": 1008, "message": "…", "data": {"path": "…", "help": "error/io-error"}}}
```
