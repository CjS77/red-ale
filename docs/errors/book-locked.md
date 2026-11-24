<!-- SPDX-License-Identifier: GFDL-1.1-no-invariants-or-later -->
---
id: error/book-locked
related: method/book.open
summary: Another program holds the book's lock.
---
**Cause.** GnuCash, or another red-ale, has the book open for writing. An XML book is locked by a `.LCK` file beside
it (`data.path` is that file); an SQLite book by a row in its `gnclock` table (`data.path` is the book and
`data.holder` the row's `hostname` and `pid`). With no `holder`, another program was writing the SQLite book for
longer than red-ale's 5 second wait.

**Fix.** Close the other program and call again. Open the book with `readOnly: true` to look at it meanwhile; a
read-only open takes no lock.

A program that was killed (a crash, a power cut, a stopped container) leaves its lock behind, and every open is refused
until it is cleared. If you know no program has the book open, clear it with `red-ale unlock <book>`, or
`red-ale unlock <folder>` for every book in a folder (see [Back up and recover a book](guide/back-up-and-recover)). Never
clear the lock of a book GnuCash or another red-ale has open: two programs writing one book can lose data.
