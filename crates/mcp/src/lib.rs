//! MCP (Model Context Protocol) tool layer over the core command API.
//!
//! Layer 2. Plan: use the `rmcp` crate with stdio transport and an optional streamable HTTP
//! transport. Each tool maps 1:1 to a core command, so agents and the UI edit models through
//! the same code path. No `rmcp` dependency yet.

/// Description of one MCP tool, as listed to clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolInfo {
    pub name: &'static str,
    pub description: &'static str,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_info_holds_fields() {
        let t = ToolInfo {
            name: "place_part",
            description: "Place a part",
        };
        assert_eq!(t.name, "place_part");
    }
}
