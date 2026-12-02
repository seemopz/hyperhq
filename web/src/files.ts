// Files people attach to a task: the server's limits, checked before anything is sent, and the
// upload itself.
import { co } from "./api";

const MAX_FILE = 16 << 20;
const MAX_TOTAL = 32 << 20;
const MAX_COUNT = 50;

/// Why the server would refuse this set, or null. Files already on the task are the server's to check.
export function filesProblem(files: { name: string; size: number }[]): string | null {
  const seen = new Set<string>();
  for (const { name, size } of files) {
    if (name.startsWith(".") || /[/\\\p{Cc}]/u.test(name) || new TextEncoder().encode(name).length > 200)
      return `${name}: a file name is up to 200 bytes, without slashes, and does not start with a dot.`;
    if (size > MAX_FILE) return `${name}: a file may have at most 16 MB.`;
    if (seen.has(name.toLowerCase())) return `${name}: two files with the same name.`;
    seen.add(name.toLowerCase());
  }
  if (files.length > MAX_COUNT) return "A task takes at most 50 files.";
  if (files.reduce((n, f) => n + f.size, 0) > MAX_TOTAL) return "A task takes at most 32 MB of files.";
  return null;
}

/// A file's URL part below its list, `/`-separated paths kept.
export const filePath = (path: string) => path.split("/").map(encodeURIComponent).join("/");

/// One after another; the error names the file that failed.
export async function uploadFiles(taskId: string, files: File[]): Promise<void> {
  for (const file of files) {
    await co("PUT", `/tasks/${encodeURIComponent(taskId)}/files/${encodeURIComponent(file.name)}`, file).catch((e) => {
      throw new Error(`${file.name}: ${e instanceof Error ? e.message : e}`);
    });
  }
}

/// What went wrong while the New task form attached files: the task's page says so.
export const uploadFailure = new Map<string, string>();

/// Queues the run a task created with `?start=later` still waits for (nothing if it ran already).
export async function startTask(taskId: string): Promise<void> {
  await co("POST", `/tasks/${encodeURIComponent(taskId)}/start`);
  uploadFailure.delete(taskId);
}

/// For a task created with `?start=later`: upload, then start. False when it was not started.
export async function attachAndStart(taskId: string, files: File[]): Promise<boolean> {
  let attached = false;
  try {
    await uploadFiles(taskId, files);
    attached = true;
    await startTask(taskId);
    return true;
  } catch (e) {
    const why = e instanceof Error ? e.message : String(e);
    uploadFailure.set(taskId, attached
      ? `The files are attached, but the agent was not started (${why}). Start it below.`
      : `Not all files were attached (${why}). The agent was not started: add what is missing here, then start it.`);
    return false;
  }
}
