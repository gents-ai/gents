//! A tool that answers every call with one fixed text.

use crate::tool::{BoxFuture, ToolCallEnvelope, ToolDefinition, ToolDyn, ToolError, ToolFootprint};

pub struct FixedTool {
    name: &'static str,
    description: &'static str,
    output: &'static str,
    footprint: ToolFootprint,
}

impl FixedTool {
    pub fn new(name: &'static str, output: &'static str) -> Self {
        Self {
            name,
            description: name,
            output,
            footprint: ToolFootprint::Barrier,
        }
    }

    pub fn with_description(mut self, description: &'static str) -> Self {
        self.description = description;
        self
    }

    pub fn with_footprint(mut self, footprint: ToolFootprint) -> Self {
        self.footprint = footprint;
        self
    }
}

impl ToolDyn for FixedTool {
    fn hidden(&self) -> bool {
        false
    }

    fn name(&self) -> String {
        self.name.into()
    }

    fn footprint(&self, _args: &str, _context: &ToolCallEnvelope) -> ToolFootprint {
        self.footprint
    }

    fn definition<'a>(&'a self, _: String) -> BoxFuture<'a, ToolDefinition> {
        Box::pin(async {
            ToolDefinition {
                name: self.name.into(),
                description: self.description.into(),
                parameters: serde_json::json!({"type":"object"}),
            }
        })
    }

    fn call<'a>(
        &'a self,
        _: String,
        _context: &'a ToolCallEnvelope,
    ) -> BoxFuture<'a, Result<String, ToolError>> {
        Box::pin(async { Ok(self.output.into()) })
    }
}
