-- How sure the machine was of its text: the mean log probability of its words, 0 or below (nearer 0 is surer).
-- NULL when the server gave none, for a person's text, and for every text written before this column.
ALTER TABLE transcripts ADD COLUMN confidence real;
ALTER TABLE transcripts_replaced ADD COLUMN confidence real;
