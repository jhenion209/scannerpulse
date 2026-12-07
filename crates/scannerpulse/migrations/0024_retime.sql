-- Retiming moves a call and the rows that key on it to a new started_at in one transaction, so their keys must be checkable at commit.
ALTER TABLE transcripts ALTER CONSTRAINT transcripts_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;
ALTER TABLE transcript_labels ALTER CONSTRAINT transcript_labels_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;
ALTER TABLE transcription_queue ALTER CONSTRAINT transcription_queue_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;
ALTER TABLE eval_calls ALTER CONSTRAINT eval_calls_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;
ALTER TABLE mapped_calls ALTER CONSTRAINT mapped_calls_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;
ALTER TABLE transcript_ratings ALTER CONSTRAINT transcript_ratings_call_id_started_at_fkey DEFERRABLE INITIALLY IMMEDIATE;

-- One row per call moved, so a run can be listed and its old time found again.
CREATE TABLE retimed_calls (
    call_id         bigint NOT NULL,
    source_id       smallint NOT NULL,
    old_started_at  timestamptz NOT NULL,
    new_started_at  timestamptz NOT NULL,
    job_id          bigint NOT NULL,
    at              timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (call_id, new_started_at)
);
CREATE INDEX retimed_calls_job ON retimed_calls (source_id, job_id);
