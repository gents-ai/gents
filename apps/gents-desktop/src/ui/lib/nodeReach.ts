/** The host of an address a device enters to reach a node
    (Lean `NodeReach.Host`). */
export type Host =
  | { kind: "v4"; octets: number[] }
  | { kind: "v6"; segments: number[] }
  | { kind: "name"; name: string };

const asciiLower = (text: string) =>
  text.replace(/[A-Z]/g, (letter) => letter.toLowerCase());

/** Lean `NodeReach.otherDevicesReach`: whether a phone or another device
    could reach a node at `host`. */
export function otherDevicesReach(host: Host): boolean {
  switch (host.kind) {
    case "v4": {
      const [a, b] = host.octets;
      return a !== 127 && a !== 0 && !(a === 169 && b === 254);
    }
    case "v6": {
      const { segments } = host;
      const loopback =
        segments.length === 8 && segments.every((s, i) => s === (i === 7 ? 1 : 0));
      const first = segments[0];
      return (
        !loopback &&
        segments.some((s) => s !== 0) &&
        (first === undefined || Math.floor(first / 64) !== Math.floor(0xfe80 / 64))
      );
    }
    case "name": {
      const lower = asciiLower(host.name);
      return !(lower === "localhost" || lower.endsWith(".localhost"));
    }
  }
}

function v6Segments(text: string): number[] | null {
  const halves = text.split("::");
  if (halves.length > 2) return null;
  const pieces = (half: string | undefined) =>
    half ? half.split(":").map((piece) => parseInt(piece, 16)) : [];
  const head = pieces(halves[0]);
  const tail = pieces(halves[1]);
  const fill = halves.length === 2 ? 8 - head.length - tail.length : 0;
  const segments = [...head, ...Array<number>(Math.max(fill, 0)).fill(0), ...tail];
  return segments.length === 8 && segments.every((s) => s >= 0 && s <= 0xffff)
    ? segments
    : null;
}

/** The host of `address`, a URL such as `http://192.168.1.20:9191`, or
    `null` when it is not one. The URL parser writes an IP host in its
    canonical form: four decimal octets, or bracketed hexadecimal IPv6
    segments. */
export function hostOf(address: string): Host | null {
  let hostname: string;
  try {
    hostname = new URL(address).hostname;
  } catch {
    return null;
  }
  if (hostname.startsWith("[") && hostname.endsWith("]")) {
    const segments = v6Segments(hostname.slice(1, -1));
    return segments ? { kind: "v6", segments } : null;
  }
  if (/^\d+\.\d+\.\d+\.\d+$/.test(hostname))
    return { kind: "v4", octets: hostname.split(".").map(Number) };
  return hostname ? { kind: "name", name: hostname } : null;
}

/** Whether a phone could use `address` to reach the node. */
export const phoneCanUse = (address: string) => {
  const host = hostOf(address);
  return host !== null && otherDevicesReach(host);
};
