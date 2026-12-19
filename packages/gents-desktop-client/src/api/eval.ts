import type { createDesktopInvoker } from "./invoke.js";
import type { DesktopApiAdapter, EvalCommand } from "./types.js";

export function createEvalCommands(
  invokeDesktop: ReturnType<typeof createDesktopInvoker>,
): Required<Pick<DesktopApiAdapter, EvalCommand>> {
  return {
    evalCatalog: (request) =>
      invokeDesktop("desktop_eval_catalog", { request }),
    evalCaseDetail: (request) =>
      invokeDesktop("desktop_eval_case_detail", { request }),
    evalLaunch: (request) =>
      invokeDesktop("desktop_eval_launch", { request }),
    evalLaunchBatch: (request) =>
      invokeDesktop("desktop_eval_launch_batch", { request }),
    evalCancel: (request) =>
      invokeDesktop("desktop_eval_cancel", { request }),
    evalListRuns: (request) =>
      invokeDesktop("desktop_eval_runs_list", { request }),
    evalRunDetail: (request) =>
      invokeDesktop("desktop_eval_run_detail", { request }),
    evalTrialDetail: (request) =>
      invokeDesktop("desktop_eval_trial_detail", { request }),
  };
}
