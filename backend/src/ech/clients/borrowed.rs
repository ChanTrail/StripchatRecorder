//! 进程级借用配置槽位：槽位与刷新在飞标志等全局状态、stale-while-
//! revalidate 式的借用确保与后台刷新，以及密钥轮换时的槽位就地更新/失效。
//!
//! Process-global borrowed-config slot: the slot and in-flight refresh flag
//! globals, stale-while-revalidate borrowing with background refresh, and
//! in-place slot update/expiry on key rotation.

use super::EchClients;
use super::race::resolve_borrowed;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
use wreq::Client;

/// 借用配置整体解析失败后的冷却时长 / Cooldown after the borrowed-config lookup fails entirely
const BORROWED_FAIL_TTL: Duration = Duration::from_secs(300);
/// 借用后台刷新失败、且槽内有旧配置续用时，到下次重试的间隔 /
/// Interval before the next refresh attempt after a failed background
/// refresh while a stale config kept serving
const BORROWED_REFRESH_RETRY: Duration = Duration::from_secs(60);

/// 借来的 ECH 配置：一个源域的 ECHConfigList + CF 任播 IP + 过期时刻。
/// 对同一 TTL 周期内的所有目标主机复用。
/// The borrowed ECH config: one source domain's ECHConfigList + CF anycast
/// IPs + expiry. Reused for every target host within its TTL.
#[derive(Clone)]
pub(super) struct Borrowed {
	/// 借来的 ECHConfigList 原始字节 / Borrowed ECHConfigList raw bytes
	pub(super) ech_list: Vec<u8>,
	/// 钉接用的 CF 任播地址（含端口）/ CF anycast pin addresses (with port)
	pub(super) addrs: Vec<SocketAddr>,
	/// 该配置的过期时刻 / Expiry instant of this config
	pub(super) expires: Instant,
}

/// 借用配置槽位：空 / 就绪 / 失败冷却中。
/// Borrowed-config slot: empty / ready / failing with cooldown.
enum BorrowSlot {
	/// 尚未借用过 / Never borrowed yet
	Empty,
	/// 持有借用配置（可能已过期，过期即 stale）/ Holds a borrowed config (possibly expired = stale)
	Ready(Borrowed),
	/// 借用失败，冷却至该时刻 / Borrow failed, cooling down until this instant
	Failed(Instant),
}

/// 进程级共享的借用配置槽位：每个 `StripchatApi::new` 都会新建一份
/// EchClients（监控、录制器、浏览页各持一份）——实例级槽位让每个新
/// 客户端都重打一遍 DoH+竞速（~10-20s），同一进程内出现多次重复的
/// 首次竞速。借用配置本就是全局可复用的（同一 public_name、同组钉接
/// 地址），改为进程级 OnceLock 共享：整个进程只有首次借用走内联
/// 竞速，任何实例可触发后台刷新，所有实例共用结果。
/// Process-global borrowed-config slot: every `StripchatApi::new` creates
/// its own EchClients (monitor, recorder, browse page each hold one) —
/// instance-level slots made every new client re-run DoH+race (~10-20s),
/// so a single process saw repeated inline first races. The borrowed
/// config is globally reusable anyway (same public_name, same pin
/// addrs), so it's a process-level OnceLock shared slot: only the very
/// first borrow races inline; any instance may kick a background
/// refresh, and every instance shares the result.
fn borrowed_slot() -> &'static Mutex<BorrowSlot> {
	/// 槽位的进程级单例存储 / Process-global singleton storage of the slot
	static SLOT: std::sync::OnceLock<Mutex<BorrowSlot>> = std::sync::OnceLock::new();
	SLOT.get_or_init(|| Mutex::new(BorrowSlot::Empty))
}

/// 进程级「借用刷新在飞」标志：多个 EchClients 实例/并发 client_for
/// 同时发现借用过期时只允许一个后台刷新 / Process-global "borrowed
/// refresh in flight" flag — only one background refresh may run even
/// when many clients notice the expiry at once
static BORROWED_REFRESHING: AtomicBool = AtomicBool::new(false);

/// 刷新在飞标志的 drop 守卫：刷新任务 panic 也照样复位，避免标志
/// 卡死导致旧配置无限续用 / Drop guard for the in-flight flag: resets
/// even if the refresh task panics, so the flag can never get stuck
struct RefreshFlagGuard;
/// 守卫析构即复位在飞标志 / Dropping the guard resets the in-flight flag
impl Drop for RefreshFlagGuard {
	/// 复位 [`BORROWED_REFRESHING`] / Resets [`BORROWED_REFRESHING`]
	fn drop(&mut self) {
		BORROWED_REFRESHING.store(false, Ordering::SeqCst);
	}
}

/// 借用配置槽位的读写方法 / Borrowed-config slot read/write methods
impl EchClients {
	/// 确保借用配置就绪：TTL 内直接复用；**过期但配置仍在 → stale-while-
	/// revalidate，立刻返回旧配置并后台刷新**（DoH+竞速在坏链路上要
	/// 10-20s，旧实现持全局槽位锁内联重借，每个 TTL 周期冻结全部
	/// client_for——日志里的周期性分片停滞正源于此）；首次借用或冷却
	/// 过后才走内联解析（持槽位锁顺带对并发首次借用去重）。
	/// Ensures the borrowed config is ready: reused within TTL; **expired
	/// but present → stale-while-revalidate — return the stale config
	/// immediately and refresh in the background** (DoH+race takes 10-20s
	/// on bad links; the old inline re-borrow held the global slot lock
	/// and froze every client_for each TTL cycle — the periodic segment
	/// stalls in the logs came from exactly that). Only a first borrow or
	/// a cooled-down failure resolves inline (the slot lock also dedupes
	/// concurrent first borrows).
	pub(super) async fn ensure_borrowed(&self) -> Option<Borrowed> {
		{
			let slot = borrowed_slot().lock().await;
			match &*slot {
				BorrowSlot::Ready(b) if b.expires > Instant::now() => {
					return Some(b.clone());
				}
				// 密钥轮换冷却：无任何可服务配置 / rotation cooldown: nothing to serve
				BorrowSlot::Failed(until) if *until > Instant::now() => return None,
				// 过期旧配置：立即续用并踢后台刷新；旧配置即便密钥已轮换，
				// per-host 探活也能用 retry_configs 就地换新
				// Stale-but-present config: keep serving it and kick a
				// background refresh; even if its key rotated, per-host
				// probing heals in place via retry_configs
				BorrowSlot::Ready(b) => {
					let b = b.clone();
					Self::spawn_borrowed_refresh(self.base.clone());
					return Some(b);
				}
				_ => {}
			}
		}

		// 无可服务配置（首次借用/失败冷却过后）：持锁内联解析。
		// 等锁期间可能已有其他实例/后台刷新写入了就绪配置——先复查。
		// Nothing to serve (first borrow / post-cooldown): resolve inline
		// under the lock. Another instance or the background refresh may
		// have populated the slot while we waited — re-check first.
		let mut slot = borrowed_slot().lock().await;
		match &*slot {
			BorrowSlot::Ready(b) if b.expires > Instant::now() => return Some(b.clone()),
			BorrowSlot::Failed(until) if *until > Instant::now() => return None,
			_ => {}
		}
		let Some(b) = resolve_borrowed(&self.base).await else {
			tracing::warn!(
				"{}",
				crate::tl!(
					"ech.borrowedResolveFailed",
					secs = BORROWED_FAIL_TTL.as_secs()
				)
			);
			*slot = BorrowSlot::Failed(Instant::now() + BORROWED_FAIL_TTL);
			return None;
		};
		*slot = BorrowSlot::Ready(b.clone());
		Some(b)
	}

	/// 后台刷新借用配置（SWR 的 R）：在飞标志去重，结果写回槽位。
	/// 刷新失败且槽内有旧配置 → 旧配置短期续约（下轮再试）；没有任何
	/// 配置才进入失败冷却 / Refreshes the borrowed config in the
	/// background (the R of SWR): deduped by the in-flight flag, writes
	/// the result back to the slot. On failure with a stale config still
	/// present → renew it briefly (retry next cycle); only enters the
	/// failure cooldown when nothing was ever borrowed
	///
	/// Params：
	/// - `doh` (`Client`)：执行 DoH 查询与竞速的传输客户端 / Transport client for the DoH lookup and race
	fn spawn_borrowed_refresh(doh: Client) {
		if BORROWED_REFRESHING.swap(true, Ordering::SeqCst) {
			return;
		}
		tokio::spawn(async move {
			let _guard = RefreshFlagGuard;
			match resolve_borrowed(&doh).await {
				Some(b) => {
					*borrowed_slot().lock().await = BorrowSlot::Ready(b);
				}
				None => {
					let mut slot = borrowed_slot().lock().await;
					match &*slot {
						BorrowSlot::Ready(old) => {
							*slot = BorrowSlot::Ready(Borrowed {
								expires: Instant::now() + BORROWED_REFRESH_RETRY,
								..old.clone()
							});
						}
						_ => {
							*slot = BorrowSlot::Failed(Instant::now() + BORROWED_FAIL_TTL);
						}
					}
				}
			}
		});
	}

	/// ECH 拒绝附带的 retry_configs（已是序列化的 ECHConfigList）：就地
	/// 更新借用槽——密钥轮换的规范恢复路径，不打 DoH。
	/// The server retry_configs attached to an ECH rejection (already a
	/// serialized ECHConfigList): updates the borrowed slot in place —
	/// the spec's key-rotation recovery path, no DoH needed.
	///
	/// Params：
	/// - `old` (`&Borrowed`)：被拒绝的旧借用配置（沿用其地址与过期时刻）/ The rejected old borrowed config (its addrs and expiry are kept)
	/// - `retry_list` (`&[u8]`)：服务端下发的新 ECHConfigList / Fresh ECHConfigList sent by the server
	pub(super) async fn apply_retry_configs(&self, old: &Borrowed, retry_list: &[u8]) {
		let new = Borrowed {
			ech_list: retry_list.to_vec(),
			addrs: old.addrs.clone(),
			expires: old.expires,
		};
		tracing::info!("{}", crate::tl!("ech.keysRotated"));
		*borrowed_slot().lock().await = BorrowSlot::Ready(new);
	}

	/// 借用配置被判失效（密钥轮换且未附新配置）：置短期冷却让请求走
	/// 回退通道，同时踢后台刷新——刷新一旦成功会提前把槽位换回
	/// Ready，ECH 通道不用干等满冷却 / Marks the borrowed config stale
	/// (key rotated with no retry configs): a short cooldown sends
	/// requests down the fallback path while a background refresh runs —
	/// as soon as it succeeds the slot flips back to Ready, so the ECH
	/// channel doesn't idle out the full cooldown
	///
	/// Params：
	/// - `ttl` (`Duration`)：失败冷却时长 / Failure cooldown duration
	pub(super) async fn expire_borrowed(&self, ttl: Duration) {
		*borrowed_slot().lock().await = BorrowSlot::Failed(Instant::now() + ttl);
		Self::spawn_borrowed_refresh(self.base.clone());
	}
}
