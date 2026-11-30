use timeshare_domain::ids::Generation;

/// Source of fresh, unique ids.
pub trait IdSource: Send + Sync {
    fn generation(&self) -> Generation;
}
