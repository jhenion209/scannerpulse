-- Whether the street names a machine hears in the talkgroup's calls are checked against the street list. Off for a
-- talkgroup from outside the list's counties: its streets are not on the list, and one that sounds alike would
-- replace a right name.
ALTER TABLE talkgroups ADD COLUMN streets boolean NOT NULL DEFAULT true;
