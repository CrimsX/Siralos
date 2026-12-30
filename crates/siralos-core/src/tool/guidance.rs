//! Advisory context contributed after a successful tool call.
//!
//! The Host supplies the concrete source; Core only carries its bounded text
//! into the next provider request as `HostReminder` history. This seam never
//! rewrites tool input, changes a result, grants authority, or affects a
//! failed, denied, or cancelled call.

use std::rc::Rc;

use serde_json::Value;

/// Tool-input JSON value supplied to a guidance source.
pub type ToolInput = Value;

/// Host-owned source of advisory provider-visible reminders.
pub trait ToolCallGuidance {
    /// Return bounded reminder text after one successful call.
    ///
    /// The caller owns the content bound. These strings carry no approval,
    /// capability, or filesystem authority; the conversation still applies
    /// its normal history budget on the next prompt.
    fn reminders_after_success(
        &self,
        tool_name: &str,
        input: &ToolInput,
    ) -> Vec<String>;
}

/// Shared handle installed on one application.
pub type SharedToolCallGuidance = Rc<dyn ToolCallGuidance>;
