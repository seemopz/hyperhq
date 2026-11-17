-- Which Telegram message carried which notification, so a reply to it can be mapped back
-- (design: docs/telegram-chat.md). Rows older than 30 days are pruned when new ones are written.
CREATE TABLE telegram_sent (
    bot_id TEXT NOT NULL, chat_id TEXT NOT NULL, message_id INTEGER NOT NULL,
    company TEXT NOT NULL, task_id TEXT, kind TEXT NOT NULL, user_id TEXT NOT NULL,
    sent_ms INTEGER NOT NULL, PRIMARY KEY (bot_id, chat_id, message_id));
