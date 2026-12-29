-- Finds the event before a given one of the same node, for the activity page.
CREATE INDEX IF NOT EXISTS idx_sync_events_node_seq ON sync_events(node_id, seq_id DESC);
