-- The approval, plan or mail a Telegram message's buttons decide (design: docs/telegram-chat.md).
ALTER TABLE telegram_sent ADD COLUMN ref_id TEXT;
