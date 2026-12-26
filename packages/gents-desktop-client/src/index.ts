export { createDesktopClient, type DesktopClient } from "./client.js";
export { decodeRuntimePreparationReport } from "./runtimePreparation.js";
export {
  createDesktopStore,
  DEFAULT_TIMING,
  type DesktopStore,
  type DesktopStoreState,
  type TimingConfig,
} from "./store.js";
export {
  tauriTransport,
  bridgeCommand,
  type DesktopTransport,
  type ClientUpdateEvent,
  type OauthProvider,
  type Unlisten,
  type UxDataWatchEvent,
} from "./transport.js";
export {
  BridgeInvokeError,
  asBridgeErrorPayload,
  normalizeInvokeError,
  packInstallRefusal,
  type BridgeErrorPayload,
} from "./errors.js";
export { createDesktopApiAdapter } from "./api/adapter.js";
export type {
  DesktopApiAdapter,
  ManagedServerAuthorityInput,
  ManagedServerStatus,
  ManagedServerResetResult,
  HomeResetDisposition,
  JoinHistoryView,
  JoinMemberView,
  JoinRequestDecideRequest,
  JoinRequestDecisionView,
  JoinRequestView,
} from "./api/types.js";
export type { MailboxItemObservation } from "./generated/MailboxItemObservation.js";
export type { NodeReachView } from "./generated/NodeReachView.js";
export type { OfferedAddressView } from "./generated/OfferedAddressView.js";
export type { QuestionReplyView } from "./generated/QuestionReplyView.js";
export type { MailboxItemObservationRequest } from "./generated/MailboxItemObservationRequest.js";
export type { IncompatibleStoreView } from "./generated/IncompatibleStoreView.js";
export type { ManagedServerToolCeiling } from "./generated/ManagedServerToolCeiling.js";
export type { FileChangeImages } from "./generated/FileChangeImages.js";
export type { FileImage } from "./generated/FileImage.js";
export type { ToolFileChanges } from "./generated/ToolFileChanges.js";
export type { ReviewedCommand } from "./generated/ReviewedCommand.js";
export type { ReviewedEdit } from "./generated/ReviewedEdit.js";
export type { ReviewedFile } from "./generated/ReviewedFile.js";
export type { ReviewUndoRequest } from "./generated/ReviewUndoRequest.js";
export type { ReviewUndone } from "./generated/ReviewUndone.js";
export type { SessionReview } from "./generated/SessionReview.js";
export * from "./events.js";
export * from "./operationalState.js";
export * from "./turnState.js";
export * from "./types.js";

export const NARROW_BREAKPOINT_PX = 760;

export * from "./sessionLiveDelta.js";
export * from "./sessionGoal.js";
export * from "./sessionTimeline.js";
export * from "./pendingQueue.js";

export * from "./firstRun.js";
export * from "./inferenceSetup.js";
export * from "./inferenceSettings.js";
export * from "./inferenceSetupForm.js";
export { PROVIDER_CREDENTIAL_KIND } from "./providerLogin.js";

export * from "./capturedContext.js";

export { parseMailboxQuestion } from "./mailboxQuestion.js";

export type { PackInstallRefusal } from "./generated/PackInstallRefusal.js";
export type { PackInstallRefusalClass } from "./generated/PackInstallRefusalClass.js";
export type { OwnerToolsRefusal } from "./generated/OwnerToolsRefusal.js";
