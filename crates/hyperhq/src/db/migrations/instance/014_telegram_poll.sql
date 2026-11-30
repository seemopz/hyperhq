-- Where `getUpdates` goes on per bot, so a restart neither handles an update twice nor
-- skips one (design: docs/telegram-chat.md). next_offset: the update id to ask for next.
CREATE TABLE telegram_poll (bot_id TEXT PRIMARY KEY, next_offset INTEGER NOT NULL);
