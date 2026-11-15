import { useState } from "react";
import { api, co } from "../../api";
import { useHotkeys } from "../../hotkeys";
import { Button, Empty, ErrorLine, Field, Modal, useAction, useShell, useToast } from "../common";
import type { InstanceUser, Member } from "./model";
import { FormActions, SectionPane } from "./parts";

const ROLES = ["member", "admin"];

/// Members with role and who they report to (org chart only). Admins change both in place and remove people (with undo);
/// the Owner also adds people of the instance, create logins and reset local passwords.
export function Members(
  { members, users, me, error, done }:
  { members: Member[]; users: InstanceUser[] | null; me: string; error: string | null; done: () => unknown },
) {
  const shell = useShell();
  const admin = shell.role === "admin";
  const toast = useToast();
  const act = useAction();
  const call = co;
  const [popup, setPopup] = useState<"add" | "login" | null>(null);
  const [reset, setReset] = useState<Member | null>(null);
  const [rename, setRename] = useState<Member | null>(null);
  const names = new Map(members.map((m) => [m.user_id, m.name]));
  const admins = members.filter((m) => m.role === "admin").length;
  const fixed = (m: Member) => m.user_id === me || (m.role === "admin" && admins === 1);
  const local = (id: string) => users?.some((u) => u.id === id && !u.directory) ?? false;
  const directory = (id: string) => users?.some((u) => u.id === id && u.directory) ?? false;
  const missing = (id: string) => users?.some((u) => u.id === id && u.directory_missing) ?? false;
  const owner = (id: string) => users?.some((u) => u.id === id && u.instance_admin) ?? false;
  // Only the changed field: another admin's change to the other one stays.
  const set = (m: Member, patch: { role?: string; reports_to?: string }) => act.run(() => call("PATCH", `/members/${encodeURIComponent(m.user_id)}`, patch), done);
  const remove = async (m: Member) => {
    if (!(await act.run(() => call("DELETE", `/members/${encodeURIComponent(m.user_id)}`), done))) return;
    toast(`Removed ${m.name}.`, () => act.run(() => call("PUT", `/members/${encodeURIComponent(m.user_id)}`, { name: m.name, role: m.role, reports_to: m.reports_to }), done));
  };
  const canAdd = admin && users !== null;
  useHotkeys(canAdd ? [{ key: "n", text: "add person", status: true, run: () => setPopup("add") }] : []);
  return (
    <SectionPane title={`members ${members.length}`} className="flush">
      <div className="tools">
        {canAdd ? <>
          <Button variant="primary" onClick={() => setPopup("add")} data-guide="add-person">[n] Add person</Button>
          <Button onClick={() => setPopup("login")}>New login</Button>
        </> : <span className="muted">{admin ? "Only the Owner adds people and creates logins." : "Only company admins change members."}</span>}
      </div>
      <ErrorLine error={error ?? act.error} />
      {members.length === 0 && <Empty title="No members yet." />}
      {members.map((m) => (
        <div key={m.user_id} className="co-line row wrap co-member">
          <span className="fill">
            {m.name}
            {m.user_id === me && <span className="muted"> · you</span>}
            {owner(m.user_id) && <> <span className="chip vio">owner</span></>}
            {directory(m.user_id) && <> <span className="chip">directory</span></>}
            {missing(m.user_id) && <> <span className="chip warn">missing from the directory</span></>}
          </span>
          {admin && !fixed(m) ? (
            <label className="mini"><span className="muted">role</span>
              <select aria-label={`Role of ${m.name}`} value={m.role} disabled={act.busy} onChange={(e) => set(m, { role: e.target.value })}>
                {ROLES.map((r) => <option key={r}>{r}</option>)}
              </select>
            </label>
          ) : <span>{m.role}{admin && <span className="muted"> · {m.user_id === me ? "your own role" : "last admin"}</span>}</span>}
          {admin ? (
            <label className="mini"><span className="muted">reports to</span>
              <select aria-label={`${m.name} reports to`} value={m.reports_to ?? ""} disabled={act.busy} onChange={(e) => set(m, { reports_to: e.target.value })}>
                <option value="">none</option>
                {members.filter((o) => o.user_id !== m.user_id).map((o) => <option key={o.user_id} value={o.user_id}>{o.name}</option>)}
              </select>
            </label>
          ) : <span className="muted">reports to {m.reports_to ? names.get(m.reports_to) ?? "?" : "none"}</span>}
          {admin && (
            <span className="row co-acts">
              {m.user_id !== me && local(m.user_id) && <Button size="sm" onClick={() => setReset(m)}>Reset password</Button>}
              {local(m.user_id) && <Button size="sm" onClick={() => setRename(m)}>Rename</Button>}
              {!fixed(m) && <Button variant="danger" size="sm" disabled={act.busy} onClick={() => remove(m)} aria-label={`Remove ${m.name}`}>Remove</Button>}
            </span>
          )}
        </div>
      ))}
      {popup === "add" && users && <AddPerson candidates={users.filter((u) => !u.disabled && !names.has(u.id))} newLogin={() => setPopup("login")} close={() => setPopup(null)} done={done} />}
      {popup === "login" && <NewLogin close={() => setPopup(null)} done={done} />}
      {reset && <ResetPassword member={reset} close={() => setReset(null)} />}
      {rename && <Rename member={rename} self={rename.user_id === me} refreshUser={shell.refreshUser} username={users?.find((u) => u.id === rename.user_id)?.username ?? ""} close={() => setRename(null)} done={done} />}
    </SectionPane>
  );
}

function AddPerson(
  { candidates, newLogin, close, done }:
  { candidates: InstanceUser[]; newLogin: () => void; close: () => void; done: () => unknown },
) {
  const [pick, setPick] = useState("");
  const [role, setRole] = useState("member");
  const act = useAction();
  const toast = useToast();
  const add = () => {
    const u = candidates.find((x) => x.id === pick)!;
    act.run(() => co("PUT", `/members/${encodeURIComponent(u.id)}`, { name: u.name, role }), async () => { await done(); toast(`Added ${u.name} as ${role}.`); close(); });
  };
  return (
    <Modal title="add a person" onClose={close} narrow>
      <form className="stack" onSubmit={(e) => { e.preventDefault(); add(); }}>
        {candidates.length ? (
          <div className="grid2">
            <Field label="Person">
              <select value={pick} onChange={(e) => setPick(e.target.value)} required autoFocus>
                <option value="">pick a login…</option>
                {candidates.map((u) => <option key={u.id} value={u.id}>{u.name} ({u.username})</option>)}
              </select>
            </Field>
            <Field label="Role">
              <select value={role} onChange={(e) => setRole(e.target.value)}>{ROLES.map((r) => <option key={r}>{r}</option>)}</select>
            </Field>
          </div>
        ) : <p className="muted">Everyone with a login is a member already.</p>}
        <ErrorLine error={act.error} />
        <div className="row wrap">
          {candidates.length > 0 && <Button variant="primary" type="submit" disabled={act.busy || !pick}>Add</Button>}
          <Button onClick={close}>Cancel</Button>
          <span className="muted push">Not in the list? <Button size="sm" onClick={newLogin}>New login</Button></span>
        </div>
      </form>
    </Modal>
  );
}

export function NewLogin({ close, done }: { close: () => void; done: () => unknown }) {
  const [username, setUsername] = useState("");
  const [email, setEmail] = useState("");
  const [name, setName] = useState("");
  const [password, setPassword] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title="new login" onClose={close} narrow>
      <form className="grid2" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => api("POST", "/api/users", { username, email, name, password }), async () => { await done(); toast(`Login for ${name} created. Add them with n.`); close(); });
      }}>
        <Field label="Username" hint="a–z, 0–9, “.”, “_”, “-”; starts with a letter">
          <input value={username} onChange={(e) => setUsername(e.target.value.toLowerCase())} required autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={32} autoFocus />
        </Field>
        <Field label="E-mail"><input type="email" value={email} onChange={(e) => setEmail(e.target.value)} required autoComplete="off" /></Field>
        <Field label="Name"><input value={name} onChange={(e) => setName(e.target.value)} required autoComplete="off" /></Field>
        <div className="full">
          <Field label="First password" hint="at least 12 characters; they change it later">
            <input type="password" autoComplete="new-password" value={password} onChange={(e) => setPassword(e.target.value)} minLength={12} required />
          </Field>
        </div>
        <div className="full"><ErrorLine error={act.error} /></div>
        <FormActions busy={act.busy} save="Create login" close={close} />
      </form>
    </Modal>
  );
}

/// The Owner sets a new local password for someone who forgot theirs; their sessions end.
function ResetPassword({ member, close }: { member: Member; close: () => void }) {
  const [password, setPassword] = useState("");
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={`reset password of ${member.name}`} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => api("PATCH", `/api/users/${encodeURIComponent(member.user_id)}`, { password }), () => { toast(`Password of ${member.name} set; their sessions ended.`); close(); });
      }}>
        <Field label="New password" hint="at least 12 characters; all their sessions end">
          <input type="password" autoComplete="new-password" minLength={12} value={password} onChange={(e) => setPassword(e.target.value)} required autoFocus />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save="Set password" close={close} />
      </form>
    </Modal>
  );
}

/// Instance admins change a local account's username; the sign-in name changes at once, so tell the person.
export function Rename({ member, self, refreshUser, username, close, done }: { member: Member; self: boolean; refreshUser: () => void; username: string; close: () => void; done: () => unknown }) {
  const [value, setValue] = useState(username);
  const act = useAction();
  const toast = useToast();
  return (
    <Modal title={`rename ${member.name}`} onClose={close} narrow>
      <form className="stack" onSubmit={(e) => {
        e.preventDefault();
        act.run(() => api("PATCH", `/api/users/${encodeURIComponent(member.user_id)}`, { username: value }), async () => { await done(); if (self) refreshUser(); toast(`${member.name} signs in as ${value} now.`); close(); });
      }}>
        <Field label="Username" hint="a–z, 0–9, “.”, “_”, “-”; starts with a letter">
          <input value={value} onChange={(e) => setValue(e.target.value.toLowerCase())} required autoComplete="off" autoCapitalize="none" spellCheck={false} maxLength={32} autoFocus />
        </Field>
        <ErrorLine error={act.error} />
        <FormActions busy={act.busy} save="Rename" close={close} />
      </form>
    </Modal>
  );
}
