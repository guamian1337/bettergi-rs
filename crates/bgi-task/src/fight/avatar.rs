//! 战斗角色配置表与运行时状态。
//!
//! 移植自 C#：
//! - `GameTask/AutoFight/Config/CombatAvatar.cs`（`combat_avatar.json` 数据模型）
//! - `GameTask/AutoFight/Model/Avatar.cs`（LastSkillTime / OcrSkillCd / GetSkillCdSeconds）
//! - `GameTask/AutoFight/Script/ESkillCdTracker.cs`（跨场 E 技能 CD 跟踪 + 兜底名单）

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde::Deserialize;

/// `combat_avatar.json` 单条角色配置（原样复制自 BetterGI 仓库）。
#[derive(Debug, Clone, Deserialize)]
pub struct CombatAvatar {
    #[serde(default)]
    pub id: String,
    /// 角色中文名（标准名）
    pub name: String,
    #[serde(rename = "nameEn", default)]
    pub name_en: String,
    #[serde(default)]
    pub weapon: String,
    #[serde(rename = "elementalType", default)]
    pub elemental_type: Option<String>,
    #[serde(rename = "normalAttack", default)]
    pub normal_attack: bool,
    #[serde(rename = "elementalSkill", default)]
    pub elemental_skill: bool,
    #[serde(rename = "skillCD", default)]
    pub skill_cd: f64,
    #[serde(rename = "skillHoldCD", default)]
    pub skill_hold_cd: f64,
    #[serde(rename = "burstCD", default)]
    pub burst_cd: f64,
    #[serde(default)]
    pub alias: Vec<String>,
}

/// `combat_avatar.json` 全表 + 别名索引。
#[derive(Debug, Clone, Default)]
pub struct CombatAvatarTable {
    entries: Vec<CombatAvatar>,
    by_name: HashMap<String, usize>,
    /// 别名 → 标准名（`AvatarAliasToStandardName` 等价物）
    alias_to_name: HashMap<String, String>,
}

impl CombatAvatarTable {
    /// 进程级共享表（数据来自 `include_str!("combat_avatar.json")`）。
    pub fn global() -> &'static Self {
        static TABLE: OnceLock<CombatAvatarTable> = OnceLock::new();
        TABLE.get_or_init(|| {
            Self::from_json(include_str!("combat_avatar.json"))
                .expect("内置 combat_avatar.json 必须可解析")
        })
    }

    pub fn from_json(json: &str) -> Result<Self, String> {
        let entries: Vec<CombatAvatar> =
            serde_json::from_str(json).map_err(|e| format!("combat_avatar.json 解析失败: {e}"))?;
        let mut table = Self {
            entries,
            ..Default::default()
        };
        for (idx, cfg) in table.entries.iter().enumerate() {
            table.by_name.insert(cfg.name.clone(), idx);
            for alias in &cfg.alias {
                table
                    .alias_to_name
                    .entry(alias.clone())
                    .or_insert_with(|| cfg.name.clone());
            }
        }
        Ok(table)
    }

    /// 标准名直查。
    pub fn get(&self, name: &str) -> Option<&CombatAvatar> {
        self.by_name.get(name).map(|&idx| &self.entries[idx])
    }

    /// 别名/标准名 → 标准名（借用自身表；找不到返回 None）。
    pub fn standardize_name(&self, name_or_alias: &str) -> Option<&str> {
        if let Some(cfg) = self.get(name_or_alias) {
            return Some(cfg.name.as_str());
        }
        self.alias_to_name.get(name_or_alias).map(String::as_str)
    }

    /// 模型输出的英文角色名 → 标准中文名。
    pub fn standardize_english_name(&self, name_en: &str) -> Option<&str> {
        self.entries
            .iter()
            .find(|cfg| cfg.name_en.eq_ignore_ascii_case(name_en))
            .map(|cfg| cfg.name.as_str())
    }

    /// 是否为已知的原神角色名（`IsGenshinAvatarName` 等价物，队伍识别 OCR 兜底校验用）。
    pub fn is_known_avatar_name(&self, name: &str) -> bool {
        self.by_name.contains_key(name)
    }

    /// OCR 缺字/噪点字容错：仅当在所有已知标准角色名中唯一命中时返回对应标准名。
    ///
    /// - 优先匹配缺字场景（`text` 长度 >= 2 且为某个标准名的子串，例如 `"涅芙"` → `"伊涅芙"`）。
    /// - 其次匹配多噪点字场景（`text` 包含某个长度 >= 2 的标准名，例如 `"一伊涅芙"` → `"伊涅芙"`）。
    /// - 命中超过 1 个角色（存在歧义，例如 `"神里"`）时返回 `None`，绝不猜测。
    pub fn unique_substring_match(&self, text: &str) -> Option<&str> {
        if text.chars().count() < 2 {
            return None;
        }
        let mut contained_in_name = self
            .entries
            .iter()
            .filter(|cfg| cfg.name != "未知角色" && cfg.name.contains(text));
        if let Some(first) = contained_in_name.next() {
            if contained_in_name.next().is_none() {
                return Some(first.name.as_str());
            }
            return None;
        }

        let mut name_in_text = self.entries.iter().filter(|cfg| {
            cfg.name != "未知角色"
                && cfg.name.chars().count() >= 2
                && text.contains(cfg.name.as_str())
        });
        if let Some(first) = name_in_text.next()
            && name_in_text.next().is_none()
        {
            return Some(first.name.as_str());
        }
        None
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// 单个角色的战斗运行时状态（Avatar.cs 的纯状态切片）。
#[derive(Debug, Clone)]
pub struct Avatar {
    /// 标准中文名
    pub name: String,
    /// 队伍序号，1 起
    pub index: usize,
    /// 手动 CD 配置：`<0` 自动推算，`>0` 用户指定秒数
    pub manual_skill_cd: f64,
    /// `LastSkillTime`：最近一次 UseSkill/AfterUseSkill 时刻
    last_skill_at: Option<Instant>,
    /// `OcrSkillCd`：OCR 读到的 CD 到期时刻（None = DateTime.MinValue）
    ocr_skill_cd_until: Option<Instant>,
}

impl Avatar {
    /// `manual_skill_cd` 为 `ActionSchedulerByCd` 解析结果，未配置传 `-1.0`。
    pub fn new(name: impl Into<String>, index: usize, manual_skill_cd: f64) -> Self {
        Self {
            name: name.into(),
            index,
            manual_skill_cd,
            last_skill_at: None,
            ocr_skill_cd_until: None,
        }
    }

    pub fn config(&self) -> Option<&'static CombatAvatar> {
        CombatAvatarTable::global().get(&self.name)
    }

    /// `LastSkillTime = UtcNow`（UseSkill/AfterUseSkill 时调用）。
    pub fn record_skill_used(&mut self, now: Instant) {
        self.last_skill_at = Some(now);
    }

    /// `OcrSkillCd = UtcNow + cd`（OCR 读到有效 CD 时调用）。
    pub fn set_ocr_cd(&mut self, now: Instant, cd_seconds: f64) {
        if cd_seconds > 0.0 {
            self.ocr_skill_cd_until = Some(now + Duration::from_secs_f64(cd_seconds));
        }
    }

    /// 分类器判定就绪时清零 OCR 记录（`OcrSkillCd = default`）。
    pub fn clear_ocr_cd(&mut self) {
        self.ocr_skill_cd_until = None;
    }

    /// `GetSkillCdSeconds` 移植（Avatar.cs:1063-1095）。
    ///
    /// 自动模式：`target = LastSkillTime >= OcrSkillCd ? LastSkillTime + max(hold,tap) : OcrSkillCd`，
    /// 剩余值超过 maxCd 时钳制并告警；手动模式：`ManualSkillCd - (now - LastSkillTime)`。
    pub fn skill_cd_seconds(&self, now: Instant) -> f64 {
        if self.manual_skill_cd < 0.0 {
            let max_cd = self
                .config()
                .map(|c| c.skill_hold_cd.max(c.skill_cd))
                .unwrap_or(0.0);
            // Option None 等价于 C# 的 DateTime.MinValue
            let target = match (self.last_skill_at, self.ocr_skill_cd_until) {
                (Some(last), Some(ocr_until)) => {
                    if last >= ocr_until {
                        last + Duration::from_secs_f64(max_cd)
                    } else {
                        ocr_until
                    }
                }
                (Some(last), None) => last + Duration::from_secs_f64(max_cd),
                (None, Some(ocr_until)) => ocr_until,
                (None, None) => return 0.0,
            };
            let remaining = match target.checked_duration_since(now) {
                Some(d) => d.as_secs_f64(),
                None => 0.0,
            };
            if remaining > max_cd {
                tracing::warn!(
                    "{}的当前技能CD大于其最大技能CD{}。如果你没有调整系统时间的话，这是一个bug。",
                    self.name,
                    max_cd
                );
                return max_cd;
            }
            return remaining;
        }

        if self.manual_skill_cd > 0.0 {
            if let Some(last) = self.last_skill_at {
                let dif = now.duration_since(last).as_secs_f64();
                if self.manual_skill_cd > dif {
                    return self.manual_skill_cd - dif;
                }
            }
        }
        0.0
    }

    /// `IsSkillReady()`。
    pub fn skill_ready(&self, now: Instant) -> bool {
        self.skill_cd_seconds(now) <= 0.0
    }
}

/// E 技能兜底类别（`ESkillCdTracker.FallbackType`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CdFallback {
    None,
    /// OCR 读不到 CD 时直接按完整 CD 记录（莉奈娅）
    SetFull,
    /// OCR 读不到且已有剩余 CD > 0 时取 min(剩余, 完整)（玛薇卡/法尔伽）
    MinRemaining,
}

fn cd_fallback_for(name: &str) -> CdFallback {
    // C# 用 OrdinalIgnoreCase，这里按小写键实现
    match name.to_lowercase().as_str() {
        "莉奈娅" => CdFallback::SetFull,
        "玛薇卡" | "法尔伽" => CdFallback::MinRemaining,
        _ => CdFallback::None,
    }
}

/// 跨场 E 技能 CD 跟踪器（`ESkillCdTracker.EReadyAt` 等价物）：角色名 → 就绪时刻。
fn e_ready_at_map() -> &'static Mutex<HashMap<String, Instant>> {
    static MAP: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn e_ready_at_key(name: &str) -> String {
    name.to_lowercase()
}

/// `ESkillCdTracker.Record`：>0 才写入，返回实际记录值。
pub fn record_e_cd(name: &str, cd_seconds: f64) -> f64 {
    if name.is_empty() || cd_seconds <= 0.0 {
        return 0.0;
    }
    let mut map = e_ready_at_map().lock().expect("e cd map poisoned");
    map.insert(
        e_ready_at_key(name),
        Instant::now() + Duration::from_secs_f64(cd_seconds),
    );
    cd_seconds
}

/// `ESkillCdTracker.ApplyFallback`：按兜底名单设置 CD，返回实际记录值（0 = 无兜底）。
pub fn apply_e_cd_fallback(name: &str) -> f64 {
    let fallback = cd_fallback_for(name);
    if fallback == CdFallback::None {
        return 0.0;
    }
    let cfg_cd = CombatAvatarTable::global()
        .get(name)
        .map(|c| {
            if c.skill_cd > 0.0 {
                c.skill_cd
            } else {
                c.skill_hold_cd
            }
        })
        .unwrap_or(0.0);
    if cfg_cd <= 0.0 {
        return 0.0;
    }

    match fallback {
        CdFallback::SetFull => {
            let recorded = record_e_cd(name, cfg_cd);
            tracing::info!("{name} 点按元素战技，cd:{recorded}秒（兜底设置）");
            recorded
        }
        CdFallback::MinRemaining => {
            let remaining = e_cd_remaining(name);
            let actual = if remaining > 0.0 {
                remaining.min(cfg_cd)
            } else {
                cfg_cd
            };
            let mut map = e_ready_at_map().lock().expect("e cd map poisoned");
            map.insert(
                e_ready_at_key(name),
                Instant::now() + Duration::from_secs_f64(actual),
            );
            tracing::info!("{name} 点按元素战技，cd:{actual}秒（兜底设置）");
            actual
        }
        CdFallback::None => 0.0,
    }
}

/// `ESkillCdTracker.GetRemainingCd`：无记录/已过期返回 0（就绪）。
pub fn e_cd_remaining(name: &str) -> f64 {
    if name.is_empty() {
        return 0.0;
    }
    let map = e_ready_at_map().lock().expect("e cd map poisoned");
    if let Some(ready_at) = map.get(&e_ready_at_key(name)) {
        return ready_at
            .checked_duration_since(Instant::now())
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
    }
    0.0
}

/// `ESkillCdTracker.IsReady`。
pub fn e_cd_ready(name: &str) -> bool {
    e_cd_remaining(name) <= 0.0
}

/// `ESkillCdTracker.Clear`（新一场战斗开始时调用）。
pub fn clear_e_cd() {
    e_ready_at_map().lock().expect("e cd map poisoned").clear();
}

#[cfg(test)]
mod tests {
    use super::*;

    // ESkillCdTracker 是进程级全局状态（与 C# static 语义一致），
    // 涉及它的测试串行执行避免互相 clear/record
    static E_CD_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn table() -> &'static CombatAvatarTable {
        CombatAvatarTable::global()
    }

    #[test]
    fn global_table_loads_builtin_json() {
        assert!(table().len() >= 100);
        assert!(table().is_known_avatar_name("钟离"));
        assert!(table().is_known_avatar_name("枫原万叶"));
        assert!(table().is_known_avatar_name("琴"));
        assert!(!table().is_known_avatar_name("不存在的角色"));
    }

    #[test]
    fn alias_resolves_to_standard_name() {
        assert_eq!(table().standardize_name("钟离"), Some("钟离"));
        assert_eq!(table().standardize_name("岩王爷"), Some("钟离"));
        assert_eq!(table().standardize_name("Zhongli"), Some("钟离"));
        assert_eq!(table().standardize_name("完全不是角色"), None);
    }

    #[test]
    fn english_model_name_resolves_to_standard_name() {
        assert_eq!(table().standardize_english_name("Kazuha"), Some("枫原万叶"));
        assert_eq!(table().standardize_english_name("kAzUhA"), Some("枫原万叶"));
        assert_eq!(table().standardize_english_name("Qin"), Some("琴"));
        assert_eq!(table().standardize_english_name("NotAnAvatar"), None);
    }

    #[test]
    fn combat_avatar_json_fields_match_schema() {
        let zhongli = table().get("钟离").expect("钟离存在");
        assert_eq!(zhongli.name_en, "Zhongli");
        assert_eq!(zhongli.elemental_type.as_deref(), Some("Geo"));
        assert!((zhongli.skill_cd - 4.0).abs() < f64::EPSILON);
        assert!((zhongli.skill_hold_cd - 12.0).abs() < f64::EPSILON);
        assert!((zhongli.burst_cd - 12.0).abs() < f64::EPSILON);
    }

    #[test]
    fn auto_cd_uses_last_skill_time_plus_max_cd() {
        let mut avatar = Avatar::new("钟离", 1, -1.0);
        let t0 = Instant::now();
        assert!((avatar.skill_cd_seconds(t0) - 0.0).abs() < f64::EPSILON);

        avatar.record_skill_used(t0);
        // max(skillCD=4, skillHoldCD=12) = 12
        assert!((avatar.skill_cd_seconds(t0) - 12.0).abs() < 1e-6);
        let later = t0 + Duration::from_secs_f64(5.0);
        assert!((avatar.skill_cd_seconds(later) - 7.0).abs() < 1e-6);
        assert!((avatar.skill_cd_seconds(t0 + Duration::from_secs_f64(12.0)) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn ocr_cd_overrides_estimate_when_newer() {
        let mut avatar = Avatar::new("钟离", 1, -1.0);
        let t0 = Instant::now();
        avatar.record_skill_used(t0);
        // OCR 记录晚于 last_skill_time：以 OCR 到期时间为准
        avatar.set_ocr_cd(t0, 3.0);
        assert!((avatar.skill_cd_seconds(t0) - 3.0).abs() < 1e-6);
        assert!((avatar.skill_cd_seconds(t0 + Duration::from_secs_f64(3.0)) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn older_estimate_wins_over_stale_ocr_record() {
        let mut avatar = Avatar::new("钟离", 1, -1.0);
        let t0 = Instant::now();
        avatar.set_ocr_cd(t0, 3.0); // OCR 到期 t0+3
        // last_skill(t0+5) 晚于 OCR 到期 → 走 last + maxCd = t0+5+12
        avatar.record_skill_used(t0 + Duration::from_secs_f64(5.0));
        let cd = avatar.skill_cd_seconds(t0 + Duration::from_secs_f64(5.0));
        assert!((cd - 12.0).abs() < 1e-6);
    }

    #[test]
    fn auto_cd_clamps_result_above_max() {
        let mut avatar = Avatar::new("钟离", 1, -1.0);
        let t0 = Instant::now();
        // OCR 到期远超 maxCd：应钳制到 maxCd（12）
        avatar.set_ocr_cd(t0, 999.0);
        assert!((avatar.skill_cd_seconds(t0) - 12.0).abs() < 1e-6);
    }

    #[test]
    fn manual_cd_counts_down_from_last_skill() {
        let mut avatar = Avatar::new("钟离", 1, 10.0);
        let t0 = Instant::now();
        assert!((avatar.skill_cd_seconds(t0) - 0.0).abs() < f64::EPSILON);
        avatar.record_skill_used(t0);
        assert!((avatar.skill_cd_seconds(t0 + Duration::from_secs_f64(3.0)) - 7.0).abs() < 1e-6);
        assert!((avatar.skill_cd_seconds(t0 + Duration::from_secs_f64(10.0)) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn e_cd_tracker_records_and_expires() {
        let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_e_cd();
        assert!((record_e_cd("测试角色", 0.0) - 0.0).abs() < f64::EPSILON);
        assert!((record_e_cd("测试角色", 5.0) - 5.0).abs() < f64::EPSILON);
        assert!((e_cd_remaining("测试角色") - 5.0).abs() < 0.1);
        assert!(e_cd_ready("从未记录的角色"));
        clear_e_cd();
        assert!(e_cd_ready("测试角色"));
    }

    #[test]
    fn e_cd_fallback_list_matches_csharp() {
        let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        assert!(cd_fallback_for("莉奈娅") == CdFallback::SetFull);
        assert!(cd_fallback_for("玛薇卡") == CdFallback::MinRemaining);
        assert!(cd_fallback_for("法尔伽") == CdFallback::MinRemaining);
        assert!(cd_fallback_for("钟离") == CdFallback::None);

        // SetFull：OCR 失败时按配置完整 CD 记录
        clear_e_cd();
        let recorded = apply_e_cd_fallback("莉奈娅");
        assert!(recorded > 0.0);
        assert!((e_cd_remaining("莉奈娅") - recorded).abs() < 0.1);
        clear_e_cd();

        // 无兜底名单的角色返回 0
        assert!((apply_e_cd_fallback("钟离") - 0.0).abs() < f64::EPSILON);
    }

    #[test]
    fn min_remaining_fallback_caps_at_config_cd() {
        let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        clear_e_cd();
        record_e_cd("玛薇卡", 2.0); // 已有剩余 2s < 配置 CD(15) → 取 2
        let recorded = apply_e_cd_fallback("玛薇卡");
        assert!((recorded - 2.0).abs() < 0.1, "recorded={recorded}");
        clear_e_cd();
    }

    #[test]
    fn unique_substring_match_handles_missing_and_extra_chars() {
        let table = CombatAvatarTable::global();
        // 缺字唯一命中
        assert_eq!(table.unique_substring_match("涅芙"), Some("伊涅芙"));
        assert_eq!(table.unique_substring_match("绫华"), Some("神里绫华"));
        // 多噪点字唯一命中
        assert_eq!(table.unique_substring_match("一伊涅芙"), Some("伊涅芙"));
        // 歧义（神里绫华 / 神里绫人）必须拒绝
        assert_eq!(table.unique_substring_match("神里"), None);
        // 单字不做子串匹配
        assert_eq!(table.unique_substring_match("伊"), None);
        assert_eq!(table.unique_substring_match("琴"), None);
    }
}
