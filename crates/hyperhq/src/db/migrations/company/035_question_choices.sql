-- The options of an open question and which one the agent recommends (JSON, `store::Choices`);
-- NULL: an open-ended question, and every other kind of item.
ALTER TABLE inbox ADD COLUMN choices TEXT;
