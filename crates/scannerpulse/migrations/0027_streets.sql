-- The street list that misheard street names are checked against: which house numbers a street has, one row
-- for each side of a block, from the files `streets import` read. Empty: transcripts get no street notes.
-- No index: about a thousand heard addresses a day each read the table once, in milliseconds.
CREATE TABLE streets (
    name text NOT NULL,
    -- N, S, E, W or two of them; empty when the street's name has none.
    direction text NOT NULL,
    -- The street's type as the files write it (Ave, St); empty when it has none.
    kind text NOT NULL,
    low integer NOT NULL,
    high integer NOT NULL
);
