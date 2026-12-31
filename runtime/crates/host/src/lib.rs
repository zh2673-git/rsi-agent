//! react-agent-host 库目标：装配组件（config/frontend/manifests/spawn）供 e2e 测试复用；
//! 宿主二进制（main.rs）是本库的薄入口。

pub mod agent_identity;
pub mod agents;
pub mod assemble;
pub mod config;
pub mod dispatch;
pub mod frontend;
pub mod groups;
pub mod heal;
pub mod instances;
pub mod manifests;
pub mod net;
pub mod outbox;
pub mod spawn;
pub mod web;
