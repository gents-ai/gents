use anyhow::Result;
use gents_service::home_state::resolve_graphql_endpoint;

use crate::cli::args::PairDeviceArgs;

pub(super) async fn pair_device(args: PairDeviceArgs) -> Result<()> {
    let enrollment = args.enrollment;
    let endpoint =
        resolve_graphql_endpoint(enrollment.graphql.as_deref(), enrollment.home.as_deref()).await?;
    let result = crate::shared_home::pair_device(
        &endpoint,
        &enrollment.request_id,
        args.device.as_str(),
        args.replace_device.as_ref().map(|device| device.as_str()),
        enrollment.lease_seconds,
    )
    .await?;
    crate::print_json(&result)
}
