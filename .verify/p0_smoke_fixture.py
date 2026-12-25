"""Build the P0-1 smoke fixture: a fake library and an evaluation database."""
import json
import pathlib
import sqlite3
import struct
import sys

root = pathlib.Path(sys.argv[1])
library = root / "library"
library.mkdir(parents=True, exist_ok=True)

for index in range(6):
    path = library / f"shoot{index % 3}" / f"{index:03}.jpg"
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(f"fixture-{index}".encode())

db_path = root / "eval.db"
if db_path.exists():
    db_path.unlink()
conn = sqlite3.connect(db_path)
conn.executescript(
    """
    CREATE TABLE albums (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, path TEXT);
    CREATE TABLE afolders (id INTEGER PRIMARY KEY AUTOINCREMENT, album_id INTEGER, name TEXT, path TEXT);
    CREATE TABLE afiles (id INTEGER PRIMARY KEY AUTOINCREMENT, folder_id INTEGER, name TEXT);
    CREATE TABLE persons (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT, name_source INTEGER NOT NULL DEFAULT 0, reviewed_at INTEGER);
    CREATE TABLE faces (id INTEGER PRIMARY KEY AUTOINCREMENT, file_id INTEGER, bbox TEXT, embedding BLOB, person_id INTEGER, embedding_model TEXT);
    CREATE TABLE cluster_snapshots (id INTEGER PRIMARY KEY AUTOINCREMENT, created_at INTEGER NOT NULL, threshold REAL NOT NULL, embedding_model TEXT NOT NULL, face_count INTEGER NOT NULL, assignment TEXT NOT NULL);
    """
)
root_path = str(library).replace("\\", "/")
conn.execute("INSERT INTO albums (id, name, path) VALUES (1, 'eval', ?)", (root_path,))
conn.execute(
    "INSERT INTO afolders (id, album_id, name, path) VALUES (1, 1, 'shoot0', ?)",
    (f"{root_path}/shoot0",),
)
for index in range(6):
    conn.execute(
        "INSERT INTO afiles (id, folder_id, name) VALUES (?1, 1, ?2)",
        (index + 1, f"{index:03}.jpg"),
    )
bbox = json.dumps(
    {"x": 1.0, "y": 2.0, "width": 112.0, "height": 112.0, "confidence": 0.9, "landmarks": None}
)
embedding = struct.pack("<4f", 0.1, 0.2, 0.3, 0.4)
# Faces 1-3 are one cluster, faces 4-6 the other.
for index in range(6):
    cluster = 1 if index < 3 else 2
    conn.execute(
        "INSERT INTO faces (id, file_id, bbox, embedding, person_id, embedding_model)"
        " VALUES (?1, ?2, ?3, ?4, ?5, 'r50')",
        (index + 1, index + 1, bbox, embedding, cluster,),
    )
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (1, 'Person 1', 1)")
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (2, 'Person 2', 1)")
# One person is confirmed, the other is not.
conn.execute("UPDATE persons SET reviewed_at = 1 WHERE id = 1")
# The human split cluster 2: face 6 now belongs to person 3.
conn.execute("INSERT INTO persons (id, name, name_source) VALUES (3, 'Person 3', 1)")
conn.execute("UPDATE faces SET person_id = 3 WHERE id = 6")
assignment = json.dumps(
    [{"face_id": i + 1, "cluster": 1 if i < 3 else 2} for i in range(6)]
)
conn.execute(
    "INSERT INTO cluster_snapshots (created_at, threshold, embedding_model, face_count, assignment)"
    " VALUES (1, 0.45, 'r50', 6, ?1)",
    (assignment,),
)
conn.commit()
conn.close()
print(json.dumps({"library": str(library), "db": str(db_path)}))
