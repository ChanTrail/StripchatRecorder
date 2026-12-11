//! 流水线数据模型：端口类型、模块描述、DAG 结构、节点执行结果
//! Pipeline Data Model: Port Types, Module Description, DAG Structure, Node Execution Result
//!
//! 定义流水线的静态数据结构，不涉及模块发现（见 `super::discovery`）或
//! DAG 执行调度（见 `super::exec`）。
//!
//! Defines the pipeline's static data structures. Does not perform module discovery
//! (see `super::discovery`) or DAG execution scheduling (see `super::exec`).
//!
//! 本文件是组装层：声明子模块并原样重导出公开模型类型，保持
//! `postprocess::pipeline::model::<item>` 路径不变。
//! This file is the assembly layer: it declares the submodules and re-exports the
//! public model types unchanged so `postprocess::pipeline::model::<item>` paths stay intact.
//!
//! 子模块划分 / Submodule layout:
//! - `types`：端口类型系统、模块参数与模块元数据 / port type system, module params and metadata
//! - `graph`：DAG 节点、边、配置与拓扑查询 / DAG nodes, edges, config and topology queries
//! - `result`：模块输出协议与节点执行结果 / module output protocol and node execution results

mod graph;
mod result;
mod types;

pub use graph::{NodeInputRef, PipelineConfig, PipelineEdge, PipelineNode};
pub use result::{ModuleOutput, NodeResult};
pub use types::{ModuleInfo, ParamDef, PortType, SEGMENT_MERGE_MODULE_ID};
