import { useState } from "react";

export function ErrorLine({ error }: { error: string | null }) {
  return error ? <p className="error" role="alert">{error}</p> : null;
}

/// Runs an action, shows its error, and calls `done` after success.
export function useAction() {
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  /// Resolves to whether `fn` succeeded, so a form can keep its input when it did not.
  // Busy until `done` (usually a reload) has finished too, so nothing is sent from stale data.
  const run = async (fn: () => Promise<unknown>, done?: () => unknown): Promise<boolean> => {
    setBusy(true);
    setError(null);
    try {
      await fn();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      setBusy(false);
      return false;
    }
    // fn went through: the result is true even if `done` fails, so a form never invites a resend.
    try {
      await done?.();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
    return true;
  };
  return { error, busy, run };
}

export function when(ms: number | null | undefined): string {
  return ms ? new Date(ms).toLocaleString() : "";
}

export function Badge({ value }: { value: string | null | undefined }) {
  if (!value) return null;
  return <span className={`badge b-${value}`}>{value.replace(/_/g, " ")}</span>;
}

/// Initial in a tile: agents get a rounded square with the horizon glow, people a plain circle.
export function Avatar({ name, agent, size = 24 }: { name: string; agent?: boolean; size?: number }) {
  const initial = name.replace(/^@/, "").charAt(0).toUpperCase() || "?";
  return (
    <span className={agent ? "avatar agent" : "avatar"} style={{ width: size, height: size, fontSize: size * 0.45 }} aria-hidden="true">
      {initial}
    </span>
  );
}
