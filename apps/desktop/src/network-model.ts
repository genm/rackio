import type { NetworkSettings, NetworkValues, NetworkField } from "./types";

export const maxAddresses = 8;
export function validPort(port: unknown): port is number | null {
  return (
    port === null ||
    (typeof port === "number" && Number.isInteger(port) && port > 0 && port <= 65535)
  );
}

// SocketAddr's display normalizes IPv6. Compare literal IPs without DNS or probes.
export function socketKey(value: string): string | null {
  const match = /^(\[[0-9a-fA-F:.]+\]|(?:\d{1,3}\.){3}\d{1,3}):(\d{1,5})$/.exec(value);
  if (!match || !validPort(Number(match[2]))) return null;
  const host = match[1];
  if (
    !host.startsWith("[") &&
    host.split(".").some((octet) => String(Number(octet)) !== octet || Number(octet) > 255)
  )
    return null;
  try {
    return new URL("https://" + host).hostname + ":" + Number(match[2]);
  } catch {
    return null;
  }
}

export function validRelay(value: string): boolean {
  if (!/^https:\/\/[^/\\]/i.test(value) || /[\s\\?#@]/.test(value)) return false;
  try {
    const url = new URL(value);
    return !!url.hostname && url.port !== "0";
  } catch {
    return false;
  }
}

function validValues(value: NetworkValues) {
  return (
    validPort(value?.bind_port) &&
    (value.relay_url === null ||
      (typeof value.relay_url === "string" && !!value.relay_url.trim())) &&
    (value.relay_ca_certificate === null ||
      (value.relay_url !== null &&
        typeof value.relay_ca_certificate === "string" &&
        !!value.relay_ca_certificate.trim())) &&
    Array.isArray(value.advertise_addresses) &&
    value.advertise_addresses.length <= maxAddresses &&
    value.advertise_addresses.every((a) => typeof a === "string" && !!a.trim()) &&
    new Set(value.advertise_addresses).size === value.advertise_addresses.length
  );
}
const fields: NetworkField[] = [
  "bind_port",
  "relay_url",
  "relay_ca_certificate",
  "advertise_addresses",
];
export function checked(snapshot: NetworkSettings): NetworkSettings {
  const { saved, effective, pending_restart: pending } = snapshot.network;
  if (
    typeof snapshot.revision !== "string" ||
    !snapshot.revision.trim() ||
    !validValues(saved) ||
    !validValues(effective) ||
    !Array.isArray(pending) ||
    new Set(pending).size !== pending.length ||
    pending.some((field) => !fields.includes(field)) ||
    fields.some(
      (field) =>
        pending.includes(field) !==
        (JSON.stringify(saved[field]) !== JSON.stringify(effective[field])),
    ) ||
    snapshot.restart_required !== pending.length > 0
  )
    throw new Error("The agent returned incomplete or inconsistent network settings.");
  return snapshot;
}
