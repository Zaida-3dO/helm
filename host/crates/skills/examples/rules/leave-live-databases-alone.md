---
before: stop
commands: sqlite3 * update*, sqlite3 * insert*, sqlite3 * delete*, sqlite3 * drop*, sqlite3 * alter*, sqlite3 * replace*
edits: *.db, *.db3, *.sqlite, *.sqlite3, *.db-wal, *.db3-wal, *.sqlite-wal, *.sqlite3-wal, *.db-shm, *.db3-shm, *.sqlite-shm, *.sqlite3-shm
---
# Leave live databases alone

A program may have this database open. Use that program's own way in, or stop it, make a copy with `.backup`, then change it. If it is a scratch database, make the call again.
