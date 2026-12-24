//! One Firecrawl MCP server for every local client: the Firecrawl Local engine
//! and the MCP tools in a single process, over HTTP on a loopback address.

pub mod api;
pub mod children;
pub mod error;
pub mod schema;
pub mod secrets;
pub mod server;
pub mod tools;
