-- The machine text a call had before it was transcribed again, so a run can be undone. Deleted with its call.
CREATE TABLE transcripts_replaced (
    call_id     bigint NOT NULL,
    started_at  timestamptz NOT NULL,
    text        text NOT NULL,
    model       text,
    updated_at  timestamptz,
    replaced_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (call_id, started_at, replaced_at),
    FOREIGN KEY (call_id, started_at) REFERENCES calls (id, started_at)
        ON DELETE CASCADE DEFERRABLE INITIALLY IMMEDIATE
);
