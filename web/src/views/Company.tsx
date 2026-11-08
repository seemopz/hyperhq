import { api, co, type Goal, type Project } from "../api";
import { usePoll } from "../poll";
import { COMPANY_SECTIONS, OPEN_SECTIONS, type CompanySection } from "../router";
import { AuditLog } from "./company/Audit";
import { Goals, Mission, Projects } from "./company/Basics";
import { DeckMirror, Gates } from "./company/Integrations";
import { Members } from "./company/Members";
import { settle, type CompanySettings, type InstanceUser, type Member } from "./company/model";
import { Routines } from "./company/Routines";
import { Settings } from "./company/Settings";
import { Templates } from "./company/Templates";
import { useShell } from "./common";
import { NotAllowed, SectionPane } from "./company/parts";
import "./Company.css";

export { ConnectorsView } from "./company/Connectors";
export { SecretsView } from "./company/Secrets";

/// One section of the company per route, each one pane: mission, goals, projects, members, settings and the company's automation.
export function CompanyView({ slug, section }: { slug: string; section: CompanySection }) {
  const call = co(slug);
  const { role } = useShell();
  const { data, reload } = usePoll(
    async () => {
      const [mission, goals, projects, members, settings, agents] = await Promise.all([
        settle(call("GET", "/mission") as Promise<{ text: string | null }>),
        settle(call("GET", "/goals") as Promise<Goal[]>),
        settle(call("GET", "/projects") as Promise<Project[]>),
        settle(call("GET", "/members") as Promise<Member[]>),
        settle(call("GET", "/settings") as Promise<CompanySettings>),
        settle(call("GET", "/agents") as Promise<{ name: string; owner_user_id: string | null }[]>),
      ]);
      // Instance admins only: the logins of the instance, for adding people and resetting passwords.
      const users = await api<InstanceUser[]>("GET", "/api/users").catch(() => null);
      const me = await api<{ user: { id: string } }>("GET", "/auth/me").then((r) => r.user.id).catch(() => "");
      return { mission, goals, projects, members, settings, agents, users, me };
    },
    0,
    [slug],
  );
  // The rest is for admins: a member who follows a link gets the reason instead of controls that would fail.
  if (role !== "admin" && !OPEN_SECTIONS.includes(section)) {
    const title = COMPANY_SECTIONS.find(([id]) => id === section)![1];
    return <SectionPane slug={slug} title={title.toLowerCase()}><NotAllowed what={title} /></SectionPane>;
  }
  if (!data) return null;
  const projects = data.projects.ok ?? [];
  const members = data.members.ok ?? [];
  switch (section) {
    case "mission":
      return <Mission slug={slug} text={data.mission.ok?.text ?? ""} error={data.mission.err} goals={data.goals.ok ?? []} done={reload} />;
    case "goals":
      return <Goals slug={slug} goals={data.goals.ok ?? []} error={data.goals.err} done={reload} />;
    case "projects":
      return <Projects slug={slug} projects={projects} members={members} settings={data.settings.ok} error={data.projects.err} done={reload} />;
    case "members":
      return <Members slug={slug} members={members} users={data.users} me={data.me} error={data.members.err} done={reload} />;
    case "settings":
      return <Settings slug={slug} values={data.settings.ok?.company ?? null} error={data.settings.err}
        agents={(data.agents.ok ?? []).filter((a) => !a.owner_user_id)} done={reload} />;
    case "routines":
      return <Routines slug={slug} projects={projects} />;
    case "templates":
      return <Templates slug={slug} done={reload} />;
    case "gates":
      return <Gates slug={slug} />;
    case "deck":
      return <DeckMirror slug={slug} projects={projects} />;
    case "audit":
      return <AuditLog slug={slug} members={members} projects={projects} />;
  }
}
