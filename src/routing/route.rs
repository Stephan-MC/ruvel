pub use super::params::{ParamBuf, Params};
pub use super::tree::{
    Constraint, FxBuildHasher, FxHashMap, FxHasher, MethodSlots, Param, Segment,
};
pub use crate::http::HandlerFn;
use crate::routing::pipeline::Pipeline;
use std::collections::HashMap;

/// Represents a registered route definition including its pre-composed execution chain
/// and metadata (name, domain, parameter constraints).
#[derive(Clone)]
pub struct Route {
    /// Pre-composed middleware + handler chain built once at registration.
    pub(crate) chain: HandlerFn,
    pub(crate) name: Option<String>,
    pub(crate) domain: Option<Box<str>>,
    pub(crate) wheres: HashMap<String, String>,
}

impl Route {
    pub(crate) fn with_details(
        handler: HandlerFn,
        middleware: &Pipeline,
        name: Option<String>,
        domain: Option<Box<str>>,
        wheres: HashMap<String, String>,
    ) -> Self {
        let chain = middleware.compose(handler);
        Self {
            chain,
            name,
            domain,
            wheres,
        }
    }

    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    pub fn domain(&self) -> Option<&str> {
        self.domain.as_deref()
    }

    pub fn wheres(&self) -> &HashMap<String, String> {
        &self.wheres
    }
}
