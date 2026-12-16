import type { AppState, Client, Host, Project } from '../types';

/** This computer, as the sidebar and the forms name it among the machines. */
export const LOCAL = 'local';

/** What the machine the window is on is called. Projects with no host are on it. */
export const HERE = 'this computer';

/** "this computer" at the start of a sentence or a label. A host keeps its name as it was given. */
export function capital(name: string): string {
  return name === HERE ? 'This computer' : name;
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

/** The clients installed on a machine: this computer's when `hostId` is null. */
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
  /** `LOCAL` for this computer, else the host's id. */
  id: string;
  name: string;
  host?: Host;
  /** The window is on this machine. */
  here: boolean;
  /**
   * The machine keeps its own sessions, with a daemon of its own: this computer always, a host
   * once it has been given one. A host without one has its sessions run from this computer.
   */
  daemon: boolean;
  projects: Project[];
}

/**
 * This computer and every host, each with its projects: its Home first, the
 * rest as they were added.
 */
export function machines(app: AppState | null | undefined): Machine[] {
  if (!app) return [];
  const on = (host: string | null) => {
    const here = app.projects.filter((p) => (p.host_id ?? null) === host);
    return [...here.filter((p) => p.home), ...here.filter((p) => !p.home)];
  };
  return [
    { id: LOCAL, name: capital(HERE), here: true, daemon: true, projects: on(null) },
    ...app.hosts.map((h) => ({ id: h.id, name: h.name, host: h, here: false, daemon: !!h.daemon, projects: on(h.id) })),
  ];
}
