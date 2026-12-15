import {
  isPermissionGranted,
  requestPermission,
  sendNotification,
} from "@tauri-apps/plugin-notification";
import { useEffect, useRef, useState } from "react";

import { desktopAlertsApi } from "./alerts-api";
import { Dashboard } from "./components/Dashboard";
import { SettingsShell } from "./components/SettingsShell";
import {
  addAdvertiseAddress,
  removeAdvertiseAddress,
  setRelay,
  bootstrapSsh,
  createPairingShare as requestPairingShare,
  fetchDesktopPreferences,
  fetchFleetSnapshot,
  fetchMachineHistory,
  fetchNetworkSettings,
  importPairingBundle,
  inspectSshHost as fetchSshHostIdentity,
  migrateLegacyPreferences,
  saveDesktopPreferences,
  setTrayIcon,
  setListenPort,
} from "./desktop-client";
import { machineNotificationTransitions } from "./notification-policy";
import {
  loadDesktopPreferences,
  notificationStateFromPreferences,
  reconcileNotificationPermission,
} from "./notification-preferences";
import { DASHBOARD, useView } from "./settings-route";
import { initialDesktopState } from "./state-model";
import type {
  DesktopPreferencesView,
  FleetNode,
  FleetSnapshot,
  HistoryRange,
  MachineDetailState,
  NodeState,
  NotificationState,
  NotificationThreshold,
  PairingStatus,
  PairingShareState,
  SshBootstrapInput,
  SshBootstrapStatus,
  SshTarget,
} from "./types";

const networkSettingsApi = {
  read: fetchNetworkSettings,
  savePort: setListenPort,
  setRelay,
  addAdvertiseAddress,
  removeAdvertiseAddress,
};

export default function App() {
  const [view, navigate] = useView();
  const [snapshot, setSnapshot] = useState<FleetSnapshot>(initialDesktopState.snapshot);
  const [pairing, setPairing] = useState<PairingStatus>(initialDesktopState.pairing);
  const [pairingShare, setPairingShare] = useState<PairingShareState>(
    initialDesktopState.pairingShare,
  );
  const [sshBootstrap, setSshBootstrap] = useState<SshBootstrapStatus>(
    initialDesktopState.sshBootstrap,
  );
  const [machineDetail, setMachineDetail] = useState<MachineDetailState>(
    initialDesktopState.machineDetail,
  );
  const [notificationState, setNotificationState] = useState<NotificationState>(
    initialDesktopState.notificationState,
  );
  // The durable preferences as last read or saved by the native shell. Only the
  // notification fields are edited here; appearance is carried through so a
  // save never overwrites a choice made elsewhere.
  const preferences = useRef<DesktopPreferencesView | null>(null);
  const changingNotification = useRef(false);
  const [notificationEditable, setNotificationEditable] = useState(false);
  const [notificationBusy, setNotificationBusy] = useState(false);
  const [notificationSaveError, setNotificationSaveError] = useState<string | null>(null);
  // Per machine, not per rack: a fleet-level state hides which box changed and
  // stays silent when a second machine fails while the first is still down.
  const previousMachineStates = useRef<Map<string, NodeState>>(new Map());

  const pairMachine = async (bundle: string) => {
    setPairing({ state: "submitting" });
    try {
      const machine = await importPairingBundle(bundle);
      setPairing({
        state: "success",
        machineName: machine.node?.display_name ?? "Machine",
      });
      const value = await fetchFleetSnapshot();
      setSnapshot(value);
    } catch (error: unknown) {
      setPairing({
        state: "error",
        message: error instanceof Error ? error.message : String(error),
      });
      throw error;
    }
  };

  const inspectSshHost = async (target: SshTarget) => {
    setSshBootstrap({ state: "checking_host" });
    try {
      const identity = await fetchSshHostIdentity(target);
      setSshBootstrap({ state: "confirming_host_key", ...identity });
    } catch (error: unknown) {
      setSshBootstrap({
        state: "failed",
        message: error instanceof Error ? error.message : String(error),
      });
    }
  };

  const createPairingShare = async () => {
    setPairingShare({ state: "loading" });
    try {
      setPairingShare({
        state: "ready",
        ...(await requestPairingShare()),
      });
    } catch (error: unknown) {
      setPairingShare({
        state: "error",
        message: error instanceof Error ? error.message : String(error),
      });
    }
  };

  const installViaSsh = async (input: SshBootstrapInput) => {
    const installation = bootstrapSsh(input, ({ stage, detail }) =>
      setSshBootstrap({ state: "running", stage, detail }),
    );
    try {
      const installed = await installation;
      setSshBootstrap({
        state: "running",
        stage: "connecting_p2p",
        detail: "Authorizing the new machine over the encrypted P2P connection",
      });
      const machine = await importPairingBundle(installed.pairingBundle);
      const machineName = machine.node?.display_name ?? input.target.host;
      setSshBootstrap({
        state: "completed",
        machineName,
        remotePlatform: installed.remotePlatform,
      });
      setPairing({ state: "success", machineName });
      setSnapshot(await fetchFleetSnapshot());
    } catch (error: unknown) {
      setSshBootstrap({
        state: "failed",
        message: error instanceof Error ? error.message : String(error),
      });
    }
  };

  const viewHistory = async (node: FleetNode, hours: HistoryRange = 24) => {
    if (node.endpointId === undefined) return;
    setMachineDetail({ state: "loading", node, hours });
    try {
      const points = await fetchMachineHistory(node.endpointId, hours);
      setMachineDetail({ state: "ready", node, hours, points });
    } catch (error: unknown) {
      setMachineDetail({
        state: "error",
        node,
        hours,
        message: error instanceof Error ? error.message : String(error),
      });
    }
  };

  // A rejection propagates to the card, which shows the shell's reason. The
  // refresh only makes the new glyph appear before the next poll; if it fails,
  // that poll reports the agent state as usual.
  const changeTrayIcon = async (node: FleetNode, icon: string | null) => {
    await setTrayIcon(node.id, icon);
    fetchFleetSnapshot().then(setSnapshot, () => undefined);
  };

  const changeHistoryRange = async (hours: HistoryRange) => {
    // The open dialog owns which machine is being queried; a range change must
    // not be able to load one machine's history under another's name.
    if (machineDetail.state === "closed") return;
    await viewHistory(machineDetail.node, hours);
  };

  /** Apply only confirmed writes; report failed saves without altering the effective preference. */
  const writeNotificationPreferences = async (
    change: (current: DesktopPreferencesView) => Promise<void>,
  ) => {
    const current = preferences.current;
    if (!notificationEditable || changingNotification.current || current === null) return;
    changingNotification.current = true;
    setNotificationBusy(true);
    setNotificationSaveError(null);
    try {
      await change(current);
    } catch (error: unknown) {
      setNotificationSaveError(
        `Could not update notification settings: ${error instanceof Error ? error.message : String(error)}`,
      );
    } finally {
      changingNotification.current = false;
      setNotificationBusy(false);
    }
  };
  const saveNotificationPreferences = async (
    current: DesktopPreferencesView,
    enabled: boolean,
    threshold: NotificationThreshold,
  ) => {
    const confirmed = await saveDesktopPreferences({
      version: 1,
      notificationsEnabled: enabled,
      notificationThreshold: threshold,
      appearance: current.appearance,
    });
    if (
      !confirmed.persisted ||
      confirmed.loadError !== null ||
      confirmed.notificationsEnabled !== enabled ||
      confirmed.notificationThreshold !== threshold
    )
      throw new Error("The saved preference could not be confirmed.");
    preferences.current = confirmed;
  };
  const enableNotifications = () =>
    writeNotificationPreferences(async (current) => {
      const threshold = current.notificationThreshold;
      const granted = (await isPermissionGranted()) || (await requestPermission()) === "granted";
      if (!granted) {
        setNotificationState({
          state: "denied",
          threshold,
          message: "Notification permission was denied by the operating system.",
        });
        return;
      }
      await saveNotificationPreferences(current, true, threshold);
      setNotificationState({ state: "enabled", threshold });
    });
  const disableNotifications = () =>
    writeNotificationPreferences(async (current) => {
      const threshold = current.notificationThreshold;
      await saveNotificationPreferences(current, false, threshold);
      setNotificationState({ state: "disabled", threshold });
    });
  const setNotificationThreshold = (threshold: NotificationThreshold) =>
    writeNotificationPreferences(async (current) => {
      await saveNotificationPreferences(current, current.notificationsEnabled, threshold);
      setNotificationState((status) => ({ ...status, threshold }));
    });

  useEffect(() => {
    let active = true;
    void loadDesktopPreferences(
      { fetchDesktopPreferences, migrateLegacyPreferences },
      window.localStorage,
    )
      .then(async (view) => {
        if (!active) return;
        const restored = notificationStateFromPreferences(view);
        setNotificationState(restored);
        const confirmed = await reconcileNotificationPermission(restored, isPermissionGranted);
        if (!active) return;
        preferences.current = view;
        setNotificationState(confirmed);
        setNotificationEditable(view.loadError === null);
      })
      .catch((error: unknown) => {
        if (!active) return;
        setNotificationState({
          state: "error",
          threshold: initialDesktopState.notificationState.threshold,
          message: `Saved preferences could not be loaded: ${
            error instanceof Error ? error.message : String(error)
          }`,
        });
      });
    return () => {
      active = false;
    };
  }, []);

  useEffect(() => {
    let active = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const refresh = async () => {
      try {
        const value = await fetchFleetSnapshot();
        if (active) setSnapshot(value);
      } catch (error: unknown) {
        if (active) {
          setSnapshot({
            daemon: "unavailable",
            nodes: [],
            message: error instanceof Error ? error.message : String(error),
          });
        }
      } finally {
        if (active) timer = setTimeout(refresh, 2_000);
      }
    };
    void refresh();
    return () => {
      active = false;
      if (timer !== undefined) clearTimeout(timer);
    };
  }, []);

  useEffect(() => {
    if (snapshot.daemon !== "connected" || snapshot.nodes.length === 0) return;
    const previous = previousMachineStates.current;
    previousMachineStates.current = new Map(
      snapshot.nodes.map((node) => [node.id, node.state] as const),
    );
    if (notificationState.state !== "enabled" || previous.size === 0) return;
    const announcements = machineNotificationTransitions(
      previous,
      snapshot.nodes,
      notificationState.threshold,
    );
    if (announcements.length === 0) return;
    try {
      for (const announcement of announcements) {
        sendNotification(announcement);
      }
    } catch (error: unknown) {
      setNotificationState({
        state: "error",
        threshold: notificationState.threshold,
        message: error instanceof Error ? error.message : String(error),
      });
    }
  }, [notificationState, snapshot]);

  const pairingControls = {
    pairing,
    pairingShare,
    sshBootstrap,
    onPair: pairMachine,
    onCreatePairingShare: createPairingShare,
    onInspectSshHost: inspectSshHost,
    onInstallViaSsh: installViaSsh,
  };

  // Monitoring and notifications live in this component, so switching views
  // only changes what is rendered: leaving Dashboard for Settings must not
  // unmount them, or notifications would stop while Settings is open.
  if (view.kind === "settings") {
    return (
      <SettingsShell
        section={view.section}
        onNavigate={(section) => navigate({ kind: "settings", section })}
        onClose={() => navigate(DASHBOARD)}
        alertsApi={desktopAlertsApi}
        networkApi={networkSettingsApi}
        snapshot={snapshot}
        pairingControls={pairingControls}
        notifications={{
          status: notificationState,
          savedEnabled: preferences.current?.notificationsEnabled ?? false,
          editable: notificationEditable,
          busy: notificationBusy,
          saveError: notificationSaveError,
          onEnable: enableNotifications,
          onDisable: () => void disableNotifications(),
          onThresholdChange: (threshold) => void setNotificationThreshold(threshold),
        }}
      />
    );
  }

  return (
    <Dashboard
      onOpenSettings={() => navigate({ kind: "settings", section: "general" })}
      snapshot={snapshot}
      {...pairingControls}
      machineDetail={machineDetail}
      onViewHistory={viewHistory}
      onCloseHistory={() => setMachineDetail(initialDesktopState.machineDetail)}
      onHistoryRangeChange={changeHistoryRange}
      onTrayIconChange={changeTrayIcon}
    />
  );
}
