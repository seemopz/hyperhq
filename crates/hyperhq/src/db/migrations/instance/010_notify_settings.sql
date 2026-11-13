-- Notification transports an instance admin sets on the System page (spec §12). One row per part
-- (public_url, telegram, smtp): the plain settings as JSON, the secret (bot token, SMTP password)
-- sealed with data_dir/instance.key. Values in hyperhq.toml take precedence over these rows.
CREATE TABLE notify_settings (
    part TEXT PRIMARY KEY CHECK (part IN ('public_url', 'telegram', 'smtp')),
    config TEXT NOT NULL,
    nonce BLOB,
    secret BLOB,
    updated_ms INTEGER NOT NULL,
    updated_by TEXT NOT NULL
);
