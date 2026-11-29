CREATE TABLE items(id INTEGER PRIMARY KEY, grp INTEGER, label TEXT, val INTEGER);
BEGIN;
WITH RECURSIVE cnt(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM cnt WHERE x<10000)
INSERT INTO items(id, grp, label, val)
SELECT x, x % 97, 'row-' || x, (x * 2654435761) & 65535 FROM cnt;
COMMIT;
CREATE INDEX idx_items_grp ON items(grp, val);
SELECT COUNT(*), MIN(id), MAX(id), SUM(val) FROM items;
SELECT grp, COUNT(*), SUM(val) FROM items WHERE grp IN (0, 17, 42, 96) GROUP BY grp ORDER BY grp;
DELETE FROM items WHERE id % 10 = 0;
VACUUM;
SELECT COUNT(*), MIN(id), MAX(id), SUM(val) FROM items;
PRAGMA integrity_check;
