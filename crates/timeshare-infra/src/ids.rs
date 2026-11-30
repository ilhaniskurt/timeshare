use timeshare_app::ports::ids::IdSource;
use timeshare_domain::dev_run::DevRunId;
use timeshare_domain::ids::Generation;

/// Random v4 uuids as generation and dev run ids.
#[derive(Clone, Copy, Debug, Default)]
pub struct UuidIds;

impl IdSource for UuidIds {
    fn generation(&self) -> Generation {
        Generation(uuid::Uuid::new_v4().to_string())
    }

    fn dev_run(&self) -> DevRunId {
        DevRunId(uuid::Uuid::new_v4().to_string())
    }
}
