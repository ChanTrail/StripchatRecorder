//! `AppState` 的构造与启动期加载：配置/日志目录定位、`settings.json` 容错读取、
//! Docker 环境变量覆盖注入，以及从拆分配置文件装配 `AppData`、播种运行时镜像并
//! 初始化并发信号量的 `new` 构造函数。
//! Construction and startup-time loading for `AppState`: config/log directory
//! resolution, tolerant `settings.json` reads, Docker env-var override injection,
//! and the `new` constructor that assembles `AppData` from the split config files,
//! seeds the runtime mirrors and initializes the concurrency semaphore.

use super::io::{
	ConfigFile, apply_settings_overrides_in, backup_invalid_config, exe_dir, load_config_file,
	load_config_or_backup,
};
use super::{AppData, AppState, MouflonKeysStore, Settings, StreamerData};
use crate::core::error::Result;
use crate::postprocess::pipeline::PipelineConfig;
use parking_lot::RwLock;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

impl AppState {
	/// 返回配置目录路径（exe_dir/config/）。
	/// Returns the config directory path (exe_dir/config/).
	pub fn config_dir() -> PathBuf {
		exe_dir().join("config")
	}

	/// 只读取 config/settings.json（去掉 UTF-8 BOM）；文件不存在、为空或解析失败时返回
	/// `Settings::default()`。不创建目录、不初始化信号量、不备份也不记日志（会被频繁调用，
	/// 无效文件的备份和警告由 [`AppState::new`] 在启动时处理一次），适合只需读取个别配置项的场景。
	///
	/// Read only config/settings.json (UTF-8 BOM stripped); returns `Settings::default()` if
	/// the file is missing, blank or fails to parse. Creates no directories, initializes no
	/// semaphores, and neither backs up nor logs (it's called often; [`AppState::new`] handles
	/// the backup and warning for an invalid file once at startup). Suitable when only a single
	/// setting is needed.
	pub fn load_settings_from_disk() -> Settings {
		let mut settings = match load_config_file(&Self::config_dir().join("settings.json")) {
			ConfigFile::Parsed(s) => s,
			ConfigFile::Missing | ConfigFile::Invalid(_) => Settings::default(),
		};
		settings.sanitize();
		settings
	}

	/// 把启动时的覆盖值（Docker 环境变量 LANGUAGE / PORT，见
	/// `server::startup::apply_docker_env_overrides`）写入 config/settings.json，在
	/// [`AppState::new`] 之前调用。返回语言是否因此改变（调用方据此重新加载日志翻译）。
	///
	/// - 文件不存在或为空：以默认值创建，再写入覆盖值（首次运行时就生成 settings.json）
	/// - 文件存在：只修改覆盖的字段，其他字段原样保留；值没有变化时不写盘
	/// - 文件无效：不处理，记录警告，交给 `AppState::new` 备份后改用默认值
	///
	/// 取代原来 Docker entrypoint 里的 `sed`：sed 在 settings.json 尚不存在时报错退出，程序
	/// 根本不会启动；文件里缺少对应字段时也不会生效。
	///
	/// Write startup overrides (the Docker LANGUAGE / PORT env vars, see
	/// `server::startup::apply_docker_env_overrides`) into config/settings.json; called before
	/// [`AppState::new`]. Returns whether the language changed as a result (the caller reloads
	/// log translations accordingly).
	///
	/// - file missing or blank: create it from defaults, then apply the overrides (so
	///   settings.json exists from the very first run)
	/// - file present: only the overridden fields change, everything else is kept; nothing is
	///   written when the values are unchanged
	/// - file invalid: left alone with a warning; `AppState::new` backs it up and uses defaults
	///
	/// Replaces the former `sed` in the Docker entrypoint: sed failed and exited when
	/// settings.json didn't exist yet, so the program never started; it also had no effect when
	/// the field was missing from the file.
	///
	/// Params：
	/// - `language` (`Option<&str>`)：Docker 环境变量 LANGUAGE 的语言覆盖值，`None` 表示不覆盖 /
	///   Language override from the Docker LANGUAGE env var, `None` = no override
	/// - `server_port` (`Option<u16>`)：Docker 环境变量 PORT 的端口覆盖值，`None` 表示不覆盖 /
	///   Port override from the Docker PORT env var, `None` = no override
	pub fn apply_settings_overrides(language: Option<&str>, server_port: Option<u16>) -> bool {
		apply_settings_overrides_in(
			&Self::config_dir().join("settings.json"),
			language,
			server_port,
		)
	}

	/// 从磁盘加载配置并初始化应用状态，确保输出目录存在。
	/// Load configuration from disk and initialize application state, ensuring the output directory exists.
	pub fn new() -> Result<Arc<Self>> {
		let config_dir = Self::config_dir();
		fs::create_dir_all(&config_dir)?;
		fs::create_dir_all(crate::recording::meta::meta_dir())?;

		// 从拆分文件加载各部分数据：读取时去掉 UTF-8 BOM，空白文件视为不存在；
		// 无法读取或解析的文件先备份再改用默认值（见 backup_invalid_config）
		// Load each section from split files: the UTF-8 BOM is stripped and blank files count
		// as missing; files that can't be read or parsed are backed up before falling back to
		// defaults (see backup_invalid_config)
		let settings_path = config_dir.join("settings.json");
		let (mut settings, settings_missing): (Settings, bool) =
			match load_config_file(&settings_path) {
				ConfigFile::Parsed(s) => (s, false),
				ConfigFile::Missing => (Settings::default(), true),
				ConfigFile::Invalid(err) => {
					backup_invalid_config(&settings_path, &err);
					(Settings::default(), false)
				}
			};

		// 归一化（如 beta 构建强制 check_prerelease）：让内存值与实际生效行为一致；
		// 若实际改动了值则标记待回写（与首次运行同一处写盘），磁盘文件随启动自愈
		// Sanitize (e.g. force check_prerelease on beta builds) so the in-memory
		// value matches the effective behavior; if it changed anything, flag the
		// file for write-back (same write site as first-run) so the on-disk file
		// self-heals at startup
		let settings_sanitized = settings.sanitize();

		// 分片输出目录旧默认值 ts_fragment 已改名为 fragment：把仍指向旧默认的
		// settings 收敛到新约定，并尝试把磁盘目录一并改名。用户自定义的路径不动；
		// 改名失败时保留旧路径，避免分片写到别处而丢失对既有数据的引用。
		// The old default segment output dir ts_fragment was renamed to fragment:
		// converge settings still pointing at the old default onto the new
		// convention and try to rename the on-disk directory alongside. Custom
		// paths are untouched; on rename failure the old path is kept so
		// segments aren't written elsewhere while existing data becomes stale.
		let old_output_default = exe_dir().join("ts_fragment");
		if std::path::Path::new(settings.output_dir.trim()) == old_output_default {
			let new_output_default = exe_dir().join("fragment");
			if old_output_default.exists()
				&& !new_output_default.exists()
				&& let Err(e) = fs::rename(&old_output_default, &new_output_default)
			{
				tracing::warn!(
					"{}",
					crate::tl!(
						"startup.outputDirRenameFailed",
						old = old_output_default.display(),
						new = new_output_default.display(),
						error = e
					)
				);
			}
			if new_output_default.exists() || !old_output_default.exists() {
				settings.output_dir = new_output_default.to_string_lossy().into_owned();
			}
		}

		// 首次运行（settings.json 不存在或为空）时立即用默认值落盘，保证文件始终存在、可被读写；
		// Server 与 Desktop 都经由此处初始化，两端行为一致。文件无效时不在此覆盖（已备份），
		// 之后第一次保存时再写入。
		//
		// On first run (settings.json absent or blank), persist the defaults immediately so the
		// file always exists and can be read/written; both Server and Desktop initialize through
		// here, so the behavior is identical on both ends. An invalid file isn't overwritten here
		// (it has been backed up); the first later save writes it.
		//
		// 归一化改动（sanitize 返回 true）也走同一写盘路径：启动即把生效值落盘，
		// 配置文件不需要等下一次保存才与行为一致。
		// Sanitize-driven changes (sanitize returned true) share this write path:
		// the effective value is persisted at startup so the config file agrees
		// with behavior without waiting for the next save.
		if settings_missing || settings_sanitized {
			let write_result = serde_json::to_string_pretty(&settings)
				.map_err(|e| e.to_string())
				.and_then(|json| fs::write(&settings_path, json).map_err(|e| e.to_string()));
			if let Err(e) = write_result {
				// 两端都在 AppState::new 之前调用 startup::init_logging_and_locale 加载了日志翻译
				// Both ends load log translations via startup::init_logging_and_locale before
				// AppState::new
				tracing::warn!(
					"{}",
					crate::tl!(
						"startup.settingsCreateFailed",
						path = settings_path.display(),
						error = e
					)
				);
			}
		}

		let streamers: Vec<StreamerData> =
			load_config_or_backup(&config_dir.join("streamers.json")).unwrap_or_default();
		let mouflon_keys: MouflonKeysStore =
			load_config_or_backup(&config_dir.join("mouflon_keys.json")).unwrap_or_default();
		let pipeline_path = config_dir.join("pipeline.json");
		let mut pipeline: PipelineConfig = match load_config_file(&pipeline_path) {
			ConfigFile::Parsed(p) => p,
			ConfigFile::Invalid(err) => {
				backup_invalid_config(&pipeline_path, &err);
				PipelineConfig::default()
			}
			// pipeline.json 不存在或为空时（首次启动），注入默认 segment_merge 节点
			// On first startup (pipeline.json absent or blank), inject default segment_merge node
			ConfigFile::Missing => {
				let mut p = PipelineConfig::default();
				// segment_merge 的 output_dir 默认指向程序所在目录下的 recordings 文件夹，
				// 与录制分片输出目录（fragment）分离，便于区分原始分片和合并后视频。
				// segment_merge output_dir defaults to the recordings folder next to the
				// executable, separate from the segment output dir (fragment), making it
				// easy to distinguish raw segments from merged videos.
				let default_output_dir = exe_dir().join("recordings").to_string_lossy().to_string();
				p.nodes.push(crate::postprocess::pipeline::PipelineNode {
					node_id: None,
					module_id: crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID.to_string(),
					params: {
						let mut m = std::collections::HashMap::new();
						m.insert("format".to_string(), serde_json::json!("mkv"));
						m.insert(
							"output_dir".to_string(),
							serde_json::json!(default_output_dir),
						);
						m.insert("split_by_streamer".to_string(), serde_json::json!(true));
						m
					},
					enabled: true,
					position: None,
					inputs: {
						let mut m = std::collections::HashMap::new();
						m.insert(
							0,
							crate::postprocess::pipeline::NodeInputRef {
								node_id: "0".to_string(),
								port: 0,
							},
						);
						m
					},
				});
				p
			}
		};

		// 旧配置的 segment_merge 节点 output_dir 可能为空——空值在模块侧的语义是
		// "写入分片目录的父目录"，与新约定（分片目录同级的 recordings 子目录，见
		// update_settings 的联动逻辑）不符。为空的节点统一填上默认推导路径。
		// segment_merge nodes in old configs may carry an empty output_dir—an
		// empty value means "the session dir's parent" on the module side, which
		// differs from the new convention (a sibling 'recordings' dir of the
		// segment dir, see the sync logic in update_settings). Fill empty nodes
		// with the default derived path.
		let default_merge_dir = PathBuf::from(&settings.output_dir)
			.parent()
			.map(|p| p.join("recordings").to_string_lossy().into_owned());
		if let Some(ref default_dir) = default_merge_dir {
			for node in &mut pipeline.nodes {
				if node.module_id != crate::postprocess::pipeline::SEGMENT_MERGE_MODULE_ID {
					continue;
				}
				let empty = node
					.params
					.get("output_dir")
					.and_then(|v| v.as_str())
					.map(|s| s.trim().is_empty())
					.unwrap_or(true);
				if empty {
					node.params
						.insert("output_dir".to_string(), serde_json::json!(default_dir));
				}
			}
		}
		let data = AppData {
			settings,
			streamers,
			mouflon_keys,
			pipeline,
		};

		fs::create_dir_all(&data.settings.output_dir)?;

		let state = Arc::new(Self {
			data: RwLock::new(data),
			config_dir,
			pp_queue: std::sync::Arc::new(crate::postprocess::queue::PpQueue::new()),
			recordings_meta_cache: crate::recording::list_cache::MetaDerivedCache::new(),
			install_tasks: parking_lot::RwLock::new(std::collections::HashMap::new()),
			poll_interval_notify_tx: RwLock::new(None),
			mouflon_sync_notify_tx: RwLock::new(None),
			notification_store: crate::core::notifications::NotificationStore::new(),
			update_state: crate::update::new_update_state(),
			ffmpeg_state: crate::ffmpeg::new_ffmpeg_state(),
			active_recording_count: std::sync::atomic::AtomicUsize::new(0),
		});

		// 同步 FFmpeg 位置首选项镜像：ffmpeg 解析逻辑逐次读取它，
		// 启动时播种 + update_settings 时更新即可保证"下一次调用立即生效"
		// Seed the FFmpeg location preference mirror: resolution reads it per
		// call — seeding here plus updating in update_settings guarantees a new
		// choice takes effect on the very next invocation
		crate::ffmpeg::set_preference(state.data.read().settings.ffmpeg_preference);
		// 同步 setup_done 镜像：auth 中间件据此决定是否放行全部 API
		// Seed the setup_done mirror: the auth middleware uses it to decide
		// whether all API routes pass
		crate::server::auth::set_setup_done(state.data.read().settings.setup_done);

		// 根据设置中的后处理并发数初始化信号量
		// Initialize the semaphore from the max_pp_concurrent setting
		let init_concurrency = state.data.read().settings.max_pp_concurrent;
		state.pp_queue.set_concurrency(init_concurrency);

		Ok(state)
	}

	/// 返回日志目录路径（可执行文件同目录下的 logs 文件夹）。
	/// Returns the log directory path (logs folder next to the executable).
	pub fn log_dir() -> PathBuf {
		exe_dir().join("logs")
	}
}
