use ecom_plugin_sdk::prelude::*;

struct TrapJob;

impl Plugin for TrapJob {}

impl JobRunner for TrapJob {
    fn run(_ctx: CallContext, _job: Job) -> Result<JobResult, PluginError> {
        panic!("plugin trap");
    }
}

ecom_plugin_sdk::export_plugin!(TrapJob);
