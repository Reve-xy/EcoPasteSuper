import type { SyncContentCategory } from "./clipboard";

export type CloudProvider = "s3" | "webdav";
export type CloudRecordRange = "all" | "categories" | "files";

export type SnapshotMode = "full" | "lite" | "categories" | "favorites";

export type SnapshotPlan =
  | { mode: Exclude<SnapshotMode, "categories"> }
  | {
      categories: SyncContentCategory[];
      favoritesOnly: boolean;
      mode: "categories";
    };

export type CloudSchedule =
  | { kind: "manual" }
  | { kind: "interval"; minutes: number }
  | { hour: number; kind: "daily"; minute: number }
  | { expression: string; kind: "cron" };

export interface CloudAutomation {
  backup: CloudSchedule;
  sync: CloudSchedule;
  snapshot: SnapshotPlan;
}

export interface CloudAutomationView extends CloudAutomation {
  nextBackupAt: string | null;
  nextSyncAt: string | null;
}

export type CloudPreferenceSection = "appearance" | "capture" | "shortcuts";

export interface CloudPreferencesPreview {
  device: string;
  revision: string;
  sections: CloudPreferenceSection[];
  uploadedAt: string;
}

export interface CloudSyncScope {
  categories: SyncContentCategory[];
  favoritesOnly: boolean;
  fileContents: boolean;
  range: CloudRecordRange;
}

export interface CloudOptionsView {
  hasPassword: boolean;
  intervalHours: number;
  prefix: string;
  retentionCount: number;
  syncIntervalHours: number;
}

export type CloudConnection =
  | {
      accessKeyId: string;
      bucket: string;
      endpoint: string;
      provider: "s3";
      region: string;
      secretAccessKey: string;
    }
  | {
      password: string;
      provider: "webdav";
      url: string;
      username: string;
    };

export type CloudSyncChange =
  | {
      action: "saveAutomation";
      automation: CloudAutomation;
      provider: CloudProvider;
    }
  | { action: "saveConnection"; connection: CloudConnection }
  | {
      action: "saveTarget";
      backupPassword: string;
      connection: CloudConnection;
      prefix: string;
    }
  | { action: "selectProvider"; provider: CloudProvider }
  | {
      action: "saveStorage";
      backupPassword: string;
      prefix: string;
      provider: CloudProvider;
    }
  | {
      action: "saveScope";
      intervalHours: number;
      provider: CloudProvider;
      scope: CloudSyncScope;
    };
