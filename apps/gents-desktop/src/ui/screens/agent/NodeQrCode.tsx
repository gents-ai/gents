import { useMemo } from "react";
import { encode } from "uqr";

/* Dark modules on a light ground with a four-module quiet zone whatever the
   app's theme: phone cameras decode only that polarity reliably. */
export function NodeQrCode({ address }: { address: string }) {
  const { size, path } = useMemo(() => {
    const qr = encode(address, { ecc: "M", border: 4 });
    let path = "";
    qr.data.forEach((row, y) =>
      row.forEach((dark, x) => {
        if (dark) path += `M${x} ${y}h1v1h-1z`;
      }),
    );
    return { size: qr.size, path };
  }, [address]);
  return (
    <svg
      role="img"
      aria-label={`QR code for ${address}`}
      viewBox={`0 0 ${size} ${size}`}
      className="size-44 shrink-0 rounded-md"
      shapeRendering="crispEdges"
    >
      <rect width={size} height={size} fill="#ffffff" />
      <path d={path} fill="#000000" />
    </svg>
  );
}
