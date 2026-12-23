-- When the locked month of a correction was last changed. A run pays a correction as it was when the run was calculated;
-- a change after that is left for the next run.
ALTER TABLE corrections ADD COLUMN changed_at timestamptz NOT NULL DEFAULT clock_timestamp();
