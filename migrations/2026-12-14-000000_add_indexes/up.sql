-- Postgres does not index foreign keys or filter columns automatically, so
-- without these every hot query is a sequential scan that grows with the CTF.

-- handler: status updates look flags up by text, once per submitted flag
CREATE INDEX flag_text_idx ON flag (text);
-- handler: polls for the (small) set of unsubmitted flags every few seconds
CREATE INDEX flag_unsubmitted_idx ON flag (id) WHERE NOT submitted;
-- execution -> flags lookups (logs, websocket updates)
CREATE INDEX flag_execution_id_idx ON flag (execution_id);
-- per-exploit flag history, and "flags since" polling
CREATE INDEX flag_exploit_id_timestamp_idx ON flag (exploit_id, timestamp);
CREATE INDEX flag_timestamp_idx ON flag (timestamp);

-- runner: recent executions of the active exploits, every tick
CREATE INDEX execution_exploit_id_finished_at_idx ON execution (exploit_id, finished_at);
CREATE INDEX execution_target_id_idx ON execution (target_id);
-- "executions since" polling
CREATE INDEX execution_started_at_idx ON execution (started_at);

-- runner: recent targets per service, every tick
CREATE INDEX target_service_created_at_idx ON target (service, created_at);
-- upload: latest NOP target for a service
CREATE INDEX target_team_service_created_at_idx ON target (team, service, created_at);
