import type { AppState, Client, DaemonStatus, Host, Project } from '../types';

/** The daemon's own machine, as the sidebar and the forms name it. */
export const LOCAL = 'local';

/**
 * What the daemon's own machine is called: this computer, unless the daemon
 * lives on a host. Projects with no host are on it.
 */
export function localName(daemon: DaemonStatus | null | undefined): string {
  return daemon?.host ? daemon.host.name : 'this computer';
}

/** What a host is called: by its name, or as this computer when the window is on it. */
export function hostName(daemon: DaemonStatus | null | undefined, host: Host): string {
  return daemon?.self_id === host.id ? 'this computer' : host.name;
}

/** "this computer" at the start of a sentence or a label. A host keeps its name as it was given. */
export function capital(name: string): string {
  return name === 'this computer' ? 'This computer' : name;
}

/** The host a project is on, or undefined on this machine. */
export function hostOf(app: AppState | null | undefined, project: Project | undefined): Host | undefined {
  const id = project?.host_id;
  return id ? app?.hosts.find((h) => h.id === id) : undefined;
}

/**
 * The clients a project's sessions can run on: the ones installed on the
 * project's machine. A session on a host runs its harness there.
 */
export function clientsFor(app: AppState | null | undefined, projectId: string | undefined): Client[] {
  const project = app?.projects.find((p) => p.id === projectId);
  return project ? clientsOn(app, project.host_id ?? null) : [];
}

/** The clients installed on a machine: the daemon's when `hostId` is null. */
export function clientsOn(app: AppState | null | undefined, hostId: string | null): Client[] {
  return app?.clients.filter((c) => (c.host_id ?? null) === hostId) ?? [];
}

/**
 * The client new sessions on a machine start on: the one picked as its
 * default while it is still there, else its first.
 */
export function machineDefault(app: AppState | null | undefined, hostId: string | null): Client | undefined {
  const clients = clientsOn(app, hostId);
  const picked = hostId ? app?.hosts.find((h) => h.id === hostId)?.default_client_id : app?.default_client_id;
  return clients.find((c) => c.id === picked) ?? clients[0];
}

/** The client a new session in the project starts on: its machine's default. */
export function defaultClientFor(app: AppState | null | undefined, projectId: string | undefined): string {
  const project = app?.projects.find((p) => p.id === projectId);
  return project ? (machineDefault(app, project.host_id ?? null)?.id ?? '') : '';
}

/** A machine and the projects on it, Home first. */
export interface Machine {
  /** `LOCAL` for the daemon's machine, else the host's id. */
  id: string;
  name: string;
  host?: Host;
  /** The window is on this machine. */
  here: boolean;
  /** The daemon runs on this machine. */
  daemon: boolean;
  projects: Project[];
}

/**
 * The daemon's machine and every host, each with its projects: its Home
 * first, the rest as they were added. While the daemon lives on a host,
 * that host comes first and this computer is one of the others.
 */
export function machines(app: AppState | null | undefined, daemon?: DaemonStatus | null): Machine[] {
  if (!app) return [];
  const on = (host: string | null) => {
    const here = app.projects.filter((p) => (p.host_id ?? null) === host);
    return [...here.filter((p) => p.home), ...here.filter((p) => !p.home)];
  };
  return [
    { id: LOCAL, name: capital(localName(daemon)), here: !daemon?.host, daemon: true, projects: on(null) },
    ...app.hosts.map((h) => ({
      id: h.id,
      name: capital(hostName(daemon, h)),
      host: h,
      here: daemon?.self_id === h.id,
      daemon: false,
      projects: on(h.id),
    })),
  ];
}
