//! 扩展路由统一汇总（在 web/mod.rs 404 之前调用）。

use super::{approvals, bots, dsh, external, mobile, topics, worktrees};
use agent_kernel_kernel::Kernel;
use serde_json::Value;
use std::sync::Arc;

pub fn is_extension_route(route: &str) -> bool {
    route.starts_with("/api/worktrees")
        || route.starts_with("/api/bots")
        || route.starts_with("/api/external")
        || route.starts_with("/api/dsh")
        || route.starts_with("/api/mobile")
        || route.starts_with("/api/topics")
        || route.starts_with("/api/approvals")
}

pub async fn route(
    kernel: &Arc<Kernel>,
    method: &str,
    route: &str,
    query: &str,
    body: &[u8],
) -> Option<(u16, Value)> {
    // 仅快速放行扩展前缀，避免常规请求逐个进入各模块。
    if !is_extension_route(route) {
        return None;
    }

    if let Some(r) = worktrees::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = bots::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = external::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = dsh::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = mobile::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = topics::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    if let Some(r) = approvals::route(kernel, method, route, query, body).await {
        return Some(r);
    }
    Some((404, super::ext_util::err("K404", format!("unknown extension route: {method} {route}"))))
}
