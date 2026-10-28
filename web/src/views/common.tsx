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
      await done?.();
      return true;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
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
