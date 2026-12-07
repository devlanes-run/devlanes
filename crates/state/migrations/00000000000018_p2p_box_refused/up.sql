-- 1 once the box refused this machine's key for this pairing, as after
-- `devlanes daemon revoke` there. A new pairing with the box clears it.
ALTER TABLE p2p_boxes ADD COLUMN refused INTEGER NOT NULL DEFAULT 0 CHECK(refused IN (0, 1));
