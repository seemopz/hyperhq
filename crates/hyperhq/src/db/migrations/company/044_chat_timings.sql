-- Chat timings (`hyperhq admin chat-timings`): when a chat run's process was started, after its
-- setup, and the effort it ran with. Empty for task runs and for chat runs from before.
ALTER TABLE runs ADD COLUMN spawned_ms INTEGER;
ALTER TABLE runs ADD COLUMN effort TEXT;
