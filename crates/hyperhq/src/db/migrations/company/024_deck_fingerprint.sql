-- What the task looked like at the last mirror pass (title, text, status), compared by content
-- instead of by time: two writes in the same millisecond must not hide a change.
ALTER TABLE deck_cards ADD COLUMN task_fingerprint TEXT NOT NULL DEFAULT '';
-- The same for the card (title, text, stack): Deck's lastModified only has seconds.
ALTER TABLE deck_cards ADD COLUMN card_fingerprint TEXT NOT NULL DEFAULT '';
