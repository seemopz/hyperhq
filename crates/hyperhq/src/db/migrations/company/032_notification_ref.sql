-- The approval, plan or mail a notification is about, so Telegram can offer buttons that decide it.
ALTER TABLE notifications ADD COLUMN ref_id TEXT;
