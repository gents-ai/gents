export type SentTurn = {
  nodeDid?: string;
  /** The running turn this queued follow-up was submitted behind. */
  queuedBehind?: string;
  queuedBehindDoc?: string;
  sessionId: string;
  requestId: string;
  queued: boolean;
  taken?: boolean;
};

export const turnKey = (requestId: string) => `turn:${requestId}`;
