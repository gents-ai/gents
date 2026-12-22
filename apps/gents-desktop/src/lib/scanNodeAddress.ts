import {
  checkPermissions,
  Format,
  requestPermissions,
  scan,
} from "@tauri-apps/plugin-barcode-scanner";

export class CameraRefusedError extends Error {
  constructor() {
    super(
      "Gents can't use the camera. Allow it in the phone's settings for Gents, or type the address.",
    );
  }
}

/** Opens the camera until it reads a QR code and returns what the code holds:
    the node address a computer running Gents shows under Other devices. */
export async function scanNodeAddress(): Promise<string> {
  let permission = await checkPermissions();
  if (permission !== "granted") permission = await requestPermissions();
  if (permission !== "granted") throw new CameraRefusedError();
  const scanned = await scan({ formats: [Format.QRCode] });
  return scanned.content.trim();
}
