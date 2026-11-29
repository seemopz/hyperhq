-- The chat with an agent each person has open in Telegram (design: docs/telegram-chat.md, slice 5).
-- follow_ms: when their last message was sent, while its answers are passed on (0: they are not).
-- last_id: the last answer passed on.
CREATE TABLE telegram_chats (
    user_id TEXT PRIMARY KEY, bot_id TEXT NOT NULL, chat_id TEXT NOT NULL,
    company TEXT NOT NULL, hq_chat TEXT NOT NULL, agent TEXT NOT NULL,
    follow_ms INTEGER NOT NULL DEFAULT 0, last_id TEXT NOT NULL DEFAULT '');
