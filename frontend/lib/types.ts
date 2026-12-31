export type Endpoint = {
  id: string;
  name: string;
  kind: string;
  status: "up" | "down" | string;
};

export type Page<T> = {
  items: T[];
  total: number;
  nextCursor?: string | null;
};

export type Port = {
  host: number | null;
  hostIp?: string | null;
  container: number;
  protocol: string;
};

export type EnvValue = { key: string; value: string };
export type LabelValue = { key: string; value: string };
export type MountEdit = { source: string; destination: string; mountType: string; readOnly: boolean };

export type Container = {
  id: string;
  name: string;
  image: string;
  state: string;
  statusText: string;
  ports: Port[];
  created: number;
  /** Present on the container list: the agent policy for this container. */
  aiAccess?: AiAccessLabel | null;
};

export type StackContainer = {
  id: string;
  name: string;
  service?: string | null;
  state: string;
};

export type Stack = {
  project: string;
  origin: "managed" | "discovered";
  hasFile: boolean;
  running: number;
  total: number;
  state: string;
  containers: StackContainer[];
};

export type StackDetail = Stack & {
  compose?: string | null;
  env?: EnvValue[] | null;
  containerDetails?: Container[];
};

export type Mount = { source: string; destination: string; mode: string };

export type Attachment = { name: string; ip: string };

export type ContainerDetail = {
  id: string;
  name: string;
  image: string;
  imageId: string;
  state: string;
  statusText: string;
  created: string;
  started: string | null;
  command: string;
  entrypoint: string;
  restartPolicy: string;
  restartMaximumRetryCount: number | null;
  ports: Port[];
  mounts: Mount[];
  networks: Attachment[];
  env: { key: string; value: string }[];
  labels: { key: string; value: string }[];
};

export type LogLine = { timestamp: string; stream: string; text: string };

export type ContainerFileEntry = {
  name: string;
  kind: "folder" | "file";
  permissions: string;
  sizeBytes: number | null;
  modifiedAt: number;
};

export type ContainerFileList = {
  path: string;
  entries: ContainerFileEntry[];
};

export type Overview = {
  engine: {
    version: string;
    apiVersion: string;
    os: string;
    cpus: number;
    memoryBytes: number;
    status: string;
  };
  counts: {
    containersRunning: number;
    containersStopped: number;
    images: number;
    volumes: number;
    networks: number;
  };
  recentContainers: Container[];
};

export type ImageItem = {
  id: string;
  tags: string[];
  sizeBytes: number;
  created: number;
};

export type Volume = {
  name: string;
  driver: string;
  mountpoint: string;
  created: string;
};

export type Network = {
  name: string;
  driver: string;
  scope: string;
  subnet: string;
  containerCount: number;
  removable: boolean;
};

export type AiAccessState = "locked" | "read" | "operate" | "immediate";

export type AiAccess = {
  state: AiAccessState;
  forcedLocked: boolean;
  reason: string;
  mount?: string | null;
  readable: boolean;
  scope?: "container" | "stack";
};

export type AiAccessItem = AiAccessLabel & {
  containerId: string;
  containerName: string;
};

export type StackAiAccessItem = AiAccessLabel & {
  project: string;
};

/** The per-row policy for a container or stack. */
export type AiAccessLabel = {
  state: AiAccessState;
  forcedLocked: boolean;
  reason: string;
  mount?: string | null;
  credential?: AiAccessState;
  lifecycle?: "immediate" | "proposal" | "denied";
  limit?: "credential" | "resource" | "forcedLock" | "none";
};

export type AgentCredential = {
  id: string;
  issuedAt: number;
  expiresAt: number;
  revokedAt: number | null;
  lastUsedAt: number | null;
  ttlSecs: number;
  idleSecs: number;
  idleDeadline: number | null;
  accessTier: AiAccessState;
  state: "active" | "expired" | "revoked" | "idle" | "none";
};

export type IssuedCredential = AgentCredential & { secret: string };

export type ProposalStatus =
  | "pending"
  | "confirmed"
  | "rejected"
  | "expired"
  | "failed"
  | "applied";

export type Proposal = {
  id: string;
  action: string;
  endpointId: string;
  containerId?: string | null;
  containerName?: string | null;
  project?: string | null;
  /** The credential that asked, when the proposal record has one. */
  credentialId?: string | null;
  payload: unknown;
  createdAt: number;
  expiresAt: number;
  status: ProposalStatus;
  decidedBy?: string | null;
  decidedAt?: number | null;
  message?: string | null;
};

export type AuditEvent = {
  id: string;
  timestamp: number;
  actor: string;
  actorKind: "human" | "ai";
  action: string;
  target: string;
  endpointId?: string;
  targetType?: string;
  executionMode?: "operator" | "proposal" | "immediate" | "denied";
  outcome: "success" | "failure" | "queued" | "unknown";
};

export type AuditPage = Page<AuditEvent> & {
  unfilteredTotal: number;
  actions: string[];
};

export type NoticeSeverity = "success" | "info" | "warning" | "error";
export type NoticeType = "action_result" | "docker_state";
export type NoticeClearReason = "manual" | "expired" | "opened";

export type AppNotification = {
  id: string;
  createdAt: number;
  expiresAt: number;
  severity: NoticeSeverity;
  type: NoticeType;
  title: string;
  body: string;
  endpointId: string;
  endpointName: string;
  resourceType: string;
  resourceId: string;
  resourceName: string;
  href: string;
  clearedAt: number | null;
  clearedReason: NoticeClearReason | null;
  occurrenceCount: number;
  lastOccurredAt: number;
};

export type NotificationPage = Page<AppNotification> & {
  unfilteredTotal: number;
  summary: {
    failures: number;
    warnings: number;
    actionResults: number;
  };
};
