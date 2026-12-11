import type { SyncContentCategory } from "./clipboard";

export type DevicePushMode = "manual" | "favorites" | "categories" | "files";

export interface DeviceTransferPreferences {
  autoCopy: boolean;
  categories: SyncContentCategory[];
  mode: DevicePushMode;
  port: number;
  receiveEnabled: boolean;
  target: string | null;
}

export interface DeviceTransferPeer {
  address: string;
  id: string;
  name: string;
}

export interface DeviceTransferPeerInput {
  address: string;
  id: string | null;
  name: string;
  token: string;
}

export interface DeviceTransferActivity {
  at: string;
  clipboardFailed: boolean;
  message: string | null;
  peer: string;
  success: boolean;
  tested: boolean;
}

export interface DeviceTransferFailure {
  at: string;
  id: string;
  message: string;
  peer: string;
  retryable: boolean;
}

export type DeviceTransferPairing = Omit<DeviceTransferPeerInput, "id">;

export interface DeviceTransferView {
  failures: DeviceTransferFailure[];
  lastFileReceivedAt: string | null;
  activity: DeviceTransferActivity | null;
  address: string;
  peers: DeviceTransferPeer[];
  preferences: DeviceTransferPreferences;
  receiverError: string | null;
  running: boolean;
}
