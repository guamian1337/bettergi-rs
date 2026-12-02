//! 战斗引擎 Mock 单测（I/O 全部注入，sleep 为 no-op）。

use super::*;
use crate::fight::avatar::{Avatar, CombatAvatar, clear_e_cd, e_cd_ready, e_cd_remaining};
use crate::fight::io::{
    ESkillReadiness, FightError, FightIo, FightLogLevel as L, SkillCdState, TeamRecognition,
    fight_vk,
};
use crate::fight::parser::{CombatScriptBag, parse_context};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;

/// ESkillCdTracker 是进程级全局状态，涉及 run()/execute_once 的测试串行执行。
static E_CD_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// 极简 Mock：记录输入序列，CV 结果可编程。
struct MockFightIo {
    cancel_flag: Cell<bool>,
    cancel_after_actions: Option<usize>,
    team: Vec<String>,
    identities_complete: bool,
    active: i32,
    active_seq: RefCell<VecDeque<i32>>,
    allow_switch_to_active: bool,
    has_index_rect_seq: RefCell<VecDeque<bool>>,
    read_cd: Option<f64>,
    read_cd_calls: Cell<usize>,
    e_states: RefCell<VecDeque<Option<ESkillReadiness>>>,
    e_state_calls: Cell<usize>,
    pixels: Option<[(u8, u8, u8); 2]>,
    in_main_ui: bool,
    in_revive: bool,
    swimming: bool,
    recover_swimming_calls: Cell<usize>,
    burst_states: RefCell<VecDeque<SkillCdState>>,
    prepare_calls: Cell<usize>,
    actions: RefCell<Vec<String>>,
    failure_records: RefCell<Vec<(String, String)>>,
    total_sleep_ms: RefCell<u64>,
    pick_calls: RefCell<Vec<u64>>,
    tp_calls: RefCell<u32>,
}

impl MockFightIo {
    fn new(team: &[&str]) -> Self {
        Self {
            cancel_flag: Cell::new(false),
            cancel_after_actions: None,
            team: team.iter().map(|s| s.to_string()).collect(),
            identities_complete: true,
            active: 1,
            active_seq: RefCell::new(VecDeque::new()),
            allow_switch_to_active: true,
            has_index_rect_seq: RefCell::new(VecDeque::new()),
            read_cd: None,
            read_cd_calls: Cell::new(0),
            e_states: RefCell::new(VecDeque::new()),
            e_state_calls: Cell::new(0),
            pixels: None,
            in_main_ui: false,
            in_revive: false,
            swimming: false,
            recover_swimming_calls: Cell::new(0),
            burst_states: RefCell::new(VecDeque::new()),
            prepare_calls: Cell::new(0),
            actions: RefCell::new(Vec::new()),
            failure_records: RefCell::new(Vec::new()),
            total_sleep_ms: RefCell::new(0),
            pick_calls: RefCell::new(Vec::new()),
            tp_calls: RefCell::new(0),
        }
    }

    fn act(&self, s: String) {
        let mut actions = self.actions.borrow_mut();
        actions.push(s);
        if let Some(limit) = self.cancel_after_actions {
            if actions.len() >= limit {
                self.cancel_flag.set(true);
            }
        }
    }

    fn actions(&self) -> Vec<String> {
        self.actions.borrow().clone()
    }

    fn count(&self, exact: &str) -> usize {
        self.actions
            .borrow()
            .iter()
            .filter(|a| a.as_str() == exact)
            .count()
    }

    fn active_values(&self, values: &[i32]) {
        self.active_seq.borrow_mut().extend(values.iter().copied());
    }

    fn e_values(&self, values: &[Option<ESkillReadiness>]) {
        self.e_states.borrow_mut().extend(values.iter().copied());
    }

    fn burst_values(&self, values: &[SkillCdState]) {
        self.burst_states
            .borrow_mut()
            .extend(values.iter().copied());
    }
}

impl FightIo for MockFightIo {
    fn is_cancelled(&self) -> bool {
        self.cancel_flag.get()
    }
    fn sleep_ms(&mut self, ms: u64) {
        *self.total_sleep_ms.borrow_mut() += ms;
    }
    fn log(&mut self, _level: L, message: String) {
        self.act(format!("log:{message}"));
    }
    fn record_combat_failure(&mut self, tag: &str, state: &str) {
        self.failure_records
            .borrow_mut()
            .push((tag.to_string(), state.to_string()));
    }
    fn key_tap(&mut self, vk: u16, _hold_ms: u64) {
        self.act(format!("tap:{vk:02X}"));
        if self.allow_switch_to_active && (0x31..=0x35).contains(&vk) {
            self.active = (vk - 0x30) as i32;
        }
    }
    fn key_down(&mut self, vk: u16) {
        self.act(format!("down:{vk:02X}"));
    }
    fn key_up(&mut self, vk: u16) {
        self.act(format!("up:{vk:02X}"));
    }
    fn mouse_left_click(&mut self) {
        self.act("click:L".to_string());
    }
    fn mouse_left_down(&mut self) {
        self.act("down:L".to_string());
    }
    fn mouse_left_up(&mut self) {
        self.act("up:L".to_string());
    }
    fn mouse_right_down(&mut self) {
        self.act("down:R".to_string());
    }
    fn mouse_right_up(&mut self) {
        self.act("up:R".to_string());
    }
    fn mouse_middle_click(&mut self) {
        self.act("click:M".to_string());
    }
    fn mouse_move_rel(&mut self, dx: i32, dy: i32) {
        self.act(format!("move:{dx},{dy}"));
    }
    fn mouse_wheel(&mut self, n: i32) {
        self.act(format!("wheel:{n}"));
    }
    fn prepare_combat_vision(&mut self) -> Result<(), String> {
        self.prepare_calls.set(self.prepare_calls.get() + 1);
        Ok(())
    }
    fn recognize_team(&mut self) -> Result<TeamRecognition, String> {
        let mut recognition = TeamRecognition::from_names(&self.team);
        recognition.identities_complete = self.identities_complete;
        Ok(recognition)
    }
    fn active_avatar_index(&mut self) -> i32 {
        self.active_seq
            .borrow_mut()
            .pop_front()
            .unwrap_or(self.active)
    }
    fn has_any_index_rect(&mut self) -> bool {
        self.has_index_rect_seq
            .borrow_mut()
            .pop_front()
            .unwrap_or(false)
    }
    fn read_e_skill_state(&mut self, _config: &CombatAvatar) -> Option<ESkillReadiness> {
        self.e_state_calls.set(self.e_state_calls.get() + 1);
        self.e_states.borrow_mut().pop_front().unwrap_or(None)
    }
    fn read_skill_cd(&mut self, _config: &CombatAvatar) -> Option<f64> {
        self.read_cd_calls.set(self.read_cd_calls.get() + 1);
        self.read_cd
    }
    fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
        self.pixels
    }
    fn is_in_main_ui(&mut self) -> bool {
        self.in_main_ui
    }
    fn is_in_revive_prompt(&mut self) -> bool {
        self.in_revive
    }
    fn swimming_confirm(&mut self) -> bool {
        self.swimming
    }
    fn recover_swimming(&mut self) -> Result<(), String> {
        self.recover_swimming_calls
            .set(self.recover_swimming_calls.get() + 1);
        Ok(())
    }
    fn burst_state(&mut self) -> SkillCdState {
        self.burst_states
            .borrow_mut()
            .pop_front()
            .unwrap_or(SkillCdState::Ready)
    }
    fn tp_for_recover(&mut self) -> Result<(), String> {
        *self.tp_calls.borrow_mut() += 1;
        Ok(())
    }
    fn pick_drops(&mut self, seconds: u64) {
        self.pick_calls.borrow_mut().push(seconds);
    }
}

const FINISH_PIXELS: Option<[(u8, u8, u8); 2]> = Some([(250, 250, 250), (50, 220, 240)]);

fn no_pickup_param() -> FightParam {
    FightParam {
        kazuha_pickup_enabled: false,
        pick_drops_after_fight_enabled: false,
        ..Default::default()
    }
}

#[test]
fn run_switches_attacks_and_finishes_on_check_pixels() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["测试甲A", "测试乙B", "测试丙C", "测试丁D"]);
    io.active = 3; // 初始不在 1 号位 → 需要真实切人按键
    io.pixels = FINISH_PIXELS;
    let script = parse_context("测试甲A attack(0.05), check", false, None).unwrap();
    let param = no_pickup_param();
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    let actions = io.actions();
    // 切到测试甲A：X(58) + 数字键 1(31)
    assert!(actions.iter().any(|a| a == "tap:58"));
    assert!(actions.iter().any(|a| a == "tap:31"));
    // 攻击
    assert!(actions.iter().any(|a| a == "click:L"));
    // check → 按 L(4C) 打开编队界面，判定成功后按 X(58) 关闭 + 再按 L 取消换队
    assert!(io.count("tap:4C") >= 2);
}

#[test]
fn run_timeout_aborts_before_first_command() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲1", "乙1", "丙1", "丁1"]);
    let script = parse_context("甲1 attack(0.05)", false, None).unwrap();
    let param = FightParam {
        timeout_seconds: 0,
        finish_detect_enabled: false,
        ..no_pickup_param()
    };
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Timeout);
    assert_eq!(io.count("click:L"), 0);
}

#[test]
fn run_rotates_through_team_and_bursts() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲2", "乙2", "丙2", "丁2"]);
    io.pixels = FINISH_PIXELS;
    let script =
        parse_context("甲2 attack(0.05);乙2 e;丙2 attack(0.05);丁2 q", false, None).unwrap();
    let param = no_pickup_param();
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    assert_eq!(result.stats.count_fight, 4);
    let actions = io.actions();
    // E(45)、Q(51)、各角色数字键 2/3/4
    assert!(actions.iter().any(|a| a == "tap:45"));
    assert!(actions.iter().any(|a| a == "tap:51"));
    assert!(actions.iter().any(|a| a == "tap:32"));
    assert!(actions.iter().any(|a| a == "tap:33"));
    assert!(actions.iter().any(|a| a == "tap:34"));
}

#[test]
fn cd_skip_logs_and_skips_second_round() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲3", "乙3", "丙3", "丁3"]);
    io.read_cd = Some(2.0); // E 后 OCR 到 2.0 秒（≤ 甲3 配置 skillCD=4 → 合法）
    io.pixels = FINISH_PIXELS;
    let script = parse_context("甲3 e;甲3 attack(0.05), check", false, None).unwrap();
    let param = FightParam {
        action_scheduler_by_cd: "甲3,10;".to_string(),
        ..no_pickup_param()
    };
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    // E 只放了一次；同名 attack 因手动 CD 在冷却被跳过
    assert_eq!(io.count("tap:45"), 1);
    assert_eq!(io.count("click:L"), 0);
    assert!(io.actions().iter().any(|a| a.contains("cd冷却")));
}

#[test]
fn e_skill_cd_recorded_via_ocr() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离", "乙4", "丙4", "丁4"]);
    io.read_cd = Some(3.0);
    io.pixels = FINISH_PIXELS;
    let script = parse_context("钟离 e, check", false, None).unwrap();
    let param = no_pickup_param();
    run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert!(!e_cd_ready("钟离"));
    assert!((e_cd_remaining("钟离") - 3.0).abs() < 0.2);
}

#[test]
fn execute_once_runs_current_avatar_commands_without_team() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲5"]);
    let script = parse_context("attack(0.05),e,w(0.05),scroll(1)", false, None).unwrap();
    execute_once(&mut io, &script, Some(&mut [])).unwrap();
    // 空队伍时当前角色无法解析：只告警，不输入，也不回退到一号位。
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("down:57"), 0);
    assert!(io.actions().iter().any(|a| a.contains("当前出战角色未知")));
}

#[test]
fn execute_once_requires_team_avatar_when_no_placeholder() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲6"]);
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![
        Avatar::new("甲6", 1, -1.0),
        Avatar::new("乙6", 2, -1.0),
        Avatar::new("丙6", 3, -1.0),
        Avatar::new("丁6", 4, -1.0),
    ];
    execute_once(&mut io, &script, Some(&mut team.as_mut_slice())).unwrap();
    // 钟离不在队伍：WARN 并跳过，不执行 E。
    assert!(
        io.actions()
            .iter()
            .any(|a| a.contains("队伍中不存在角色 钟离"))
    );
    assert_eq!(io.count("tap:45"), 0);
}

#[test]
fn switch_avatar_gives_up_after_30_rounds() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲7"]);
    io.active = 2; // 永远切不到 1 号位
    io.allow_switch_to_active = false;
    let mut avatar = Avatar::new("甲7", 1, -1.0);
    let err = switch_avatar(&mut io, &mut avatar, true).unwrap_err();
    assert_eq!(
        err,
        FightError::Switch {
            name: "甲7".to_string(),
            attempts: 30,
        }
    );
    // 每轮 X + 数字键 1，另有第 11 轮脱困补发一次
    assert_eq!(io.count("tap:58"), 31);
    assert_eq!(io.count("tap:31"), 31);
    // 第 11 轮（i==10）战斗态触发脱困：跳跃(Space=20)
    assert!(io.count("tap:20") >= 1);
    assert!(
        io.actions()
            .iter()
            .any(|a| a.contains("[切人] target=甲7 result=Failed attempts=30"))
    );
}

#[test]
fn revive_prompt_aborts_with_statue_tp() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲8", "乙8", "丙8", "丁8"]);
    io.in_revive = true;
    io.pixels = FINISH_PIXELS;
    let script = parse_context("甲8 e", false, None).unwrap();
    let param = no_pickup_param();
    let err = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap_err();
    assert!(err.contains("七天神像复活"));
    assert_eq!(*io.tp_calls.borrow(), 1);
}

#[test]
fn paimon_check_cancels_finish_when_back_on_main_ui() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲9", "乙9", "丙9", "丁9"]);
    io.in_main_ui = true; // 按 L 后仍在主界面 → 本次检测无效
    io.cancel_after_actions = Some(12); // 第一轮 check 后取消，避免空转
    let script = parse_context("甲9 check", false, None).unwrap();
    let mut param = FightParam::for_pathing_party();
    param.finish.paimon_end_check_enabled = true;
    param.kazuha_pickup_enabled = false;
    param.pick_drops_after_fight_enabled = false;
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    // 派蒙可见 → check 返回 false → 继续轮转，随后被取消
    assert_eq!(result.outcome, FightOutcome::Cancelled);
    // L 打开编队界面 + 派蒙可见时按 X 取消
    assert!(io.count("tap:4C") >= 1);
    assert!(io.count("tap:58") >= 1);
}

#[test]
fn cancelled_run_reports_cancelled() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲0", "乙0", "丙0", "丁0"]);
    io.cancel_flag.set(true);
    let script = parse_context("甲0 attack(0.05)", false, None).unwrap();
    let param = no_pickup_param();
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Cancelled);
}

#[test]
fn drops_picked_after_fight_when_enabled() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲拾", "乙拾", "丙拾", "丁拾"]);
    io.pixels = FINISH_PIXELS;
    let script = parse_context("甲拾 attack(0.05);乙拾 attack(0.05), check", false, None).unwrap();
    let param = FightParam {
        kazuha_pickup_enabled: false,
        pick_drops_after_fight_enabled: true,
        pick_drops_after_fight_seconds: 7,
        ..Default::default()
    };
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    assert_eq!(*io.pick_calls.borrow(), vec![7]);
}

#[test]
fn run_accepts_non_full_team() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲", "乙"]);
    io.pixels = FINISH_PIXELS;
    let script = parse_context("甲 attack(0.05);乙 e, check", false, None).unwrap();
    let result = run(
        &mut io,
        &no_pickup_param(),
        &CombatScriptBag::single(script),
    )
    .unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    assert_eq!(result.stats.count_fight, 2);
    assert_eq!(io.prepare_calls.get(), 1);
    assert_eq!(io.count("tap:45"), 1);
}

#[test]
fn combat_rejects_incomplete_team_identities() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲", "乙"]);
    io.identities_complete = false;
    let script = parse_context("甲 e", false, None).unwrap();
    let err = run(
        &mut io,
        &no_pickup_param(),
        &CombatScriptBag::single(script),
    )
    .unwrap_err();
    assert!(err.contains("队伍存在未识别身份"));
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("tap:31"), 0);
}

#[test]
fn unmatchable_script_errors() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲异", "乙异", "丙异", "丁异"]);
    let script = parse_context("钟离 e", false, None).unwrap();
    let err = run(
        &mut io,
        &FightParam::default(),
        &CombatScriptBag::single(script),
    )
    .unwrap_err();
    assert!(err.contains("未匹配到任何战斗脚本"));
}

#[test]
fn missing_kazuha_warns_and_runs_only_qin_commands() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["琴", "班尼特"]);
    io.pixels = FINISH_PIXELS;
    let script = parse_context(
        "枫原万叶 e,moveby(100,100);琴 attack(0.05),check",
        false,
        None,
    )
    .unwrap();
    let result = run(
        &mut io,
        &no_pickup_param(),
        &CombatScriptBag::single(script),
    )
    .unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    assert_eq!(result.stats.count_fight, 1);
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("move:100,100"), 0);
    assert_eq!(io.count("tap:31"), 0); // 万叶命令不得重定向到琴/一号位
    assert_eq!(io.count("click:L"), 1);
    assert!(
        io.actions()
            .iter()
            .any(|a| a.contains("不存在角色 枫原万叶"))
    );
}

#[test]
fn missing_kazuha_and_qin_produce_no_combat_input() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离", "纳西妲"]);
    io.pixels = FINISH_PIXELS;
    let script = parse_context("枫原万叶 e;琴 e;钟离 attack(0.05),check", false, None).unwrap();
    run(
        &mut io,
        &no_pickup_param(),
        &CombatScriptBag::single(script),
    )
    .unwrap();
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("click:L"), 1);
    let actions = io.actions();
    assert!(actions.iter().any(|a| a.contains("不存在角色 枫原万叶")));
    assert!(actions.iter().any(|a| a.contains("不存在角色 琴")));
}

#[test]
fn current_avatar_unknown_never_falls_back_to_slot_one() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.active = -1;
    let script = parse_context("attack(0.01),e", false, None).unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    execute_once(&mut io, &script, Some(team.as_mut_slice())).unwrap();
    assert_eq!(io.count("click:L"), 0);
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("tap:31"), 0);
    assert!(io.actions().iter().any(|a| a.contains("不回退到一号位")));
    let failures = io.failure_records.borrow();
    assert_eq!(failures.len(), 2);
    assert!(
        failures
            .iter()
            .all(|(tag, state)| tag == "active_unknown" && state == "current_command")
    );
}

#[test]
fn current_avatar_minus_two_retries_without_input_then_skips() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.active_values(&[-2, -2, -2]);
    let script = parse_context("e", false, None).unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    execute_once(&mut io, &script, Some(team.as_mut_slice())).unwrap();
    assert_eq!(io.active_seq.borrow().len(), 0);
    assert_eq!(*io.total_sleep_ms.borrow(), 200);
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("tap:31"), 0);
}

#[test]
fn named_switch_can_start_unknown_but_verifies_target_before_action() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["班尼特", "钟离"]);
    io.active_values(&[-1, 2]);
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![Avatar::new("班尼特", 1, -1.0), Avatar::new("钟离", 2, -1.0)];
    execute_once(&mut io, &script, Some(team.as_mut_slice())).unwrap();
    assert_eq!(io.count("tap:32"), 1);
    assert_eq!(io.count("tap:45"), 1);
}

#[test]
fn same_avatar_macro_sequence_never_repeats_switch_input() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut io = MockFightIo::new(&["钟离"]);
    io.active = -1;
    io.allow_switch_to_active = false;
    let script = parse_context(
        "钟离 keydown(E),wait(0.1),moveby(10,20),keyup(E)",
        false,
        None,
    )
    .unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    execute_once(&mut io, &script, Some(team.as_mut_slice())).unwrap();
    assert_eq!(io.count("down:45"), 1);
    assert_eq!(io.count("up:45"), 1);
    assert_eq!(io.count("move:10,20"), 1);
    assert_eq!(io.count("tap:58"), 0);
    assert_eq!(io.count("tap:31"), 0);
}

#[test]
fn switch_failure_returns_typed_error_and_skips_action() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["班尼特", "钟离"]);
    io.allow_switch_to_active = false;
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![Avatar::new("班尼特", 1, -1.0), Avatar::new("钟离", 2, -1.0)];
    let err = execute_command(&mut io, &mut team, &script.commands[0], "", true).unwrap_err();
    assert!(matches!(err, FightError::Switch { attempts: 30, .. }));
    assert!(!err.is_retry());
    assert_eq!(io.count("tap:45"), 0);
    assert_eq!(io.count("tap:32"), 31); // 30 轮 + 第 11 轮脱困补发
    assert_eq!(
        io.failure_records.borrow().as_slice(),
        &[("switch_failed".to_string(), "钟离".to_string())]
    );
    assert!(io.actions().iter().any(|a| a.contains("result=Failed")));
}

#[test]
fn e_classifier_ready_then_cooldown_skips_ocr_and_records_cd() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.read_cd = Some(3.0); // 分类开启时不得使用
    io.e_values(&[
        Some(ESkillReadiness::ready()),
        Some(ESkillReadiness::cooldown(2.0)),
    ]);
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    execute_command(&mut io, &mut team, &script.commands[0], "", true).unwrap();
    assert_eq!(io.count("tap:45"), 1);
    assert_eq!(io.read_cd_calls.get(), 0);
    assert_eq!(io.e_state_calls.get(), 2);
    assert!(!e_cd_ready("钟离"));
}

#[test]
fn e_classifier_cooldown_or_unknown_has_zero_input() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    for state in [
        ESkillReadiness::cooldown(2.0),
        ESkillReadiness {
            state: SkillCdState::Cooldown,
            cd_seconds: None,
        },
        ESkillReadiness::unknown(),
    ] {
        let mut io = MockFightIo::new(&["钟离"]);
        io.read_cd = Some(3.0);
        io.e_values(&[Some(state)]);
        let script = parse_context("钟离 e", false, None).unwrap();
        let mut team = vec![Avatar::new("钟离", 1, -1.0)];
        execute_command(&mut io, &mut team, &script.commands[0], "", true).unwrap();
        assert_eq!(io.count("tap:45"), 0);
        assert_eq!(io.read_cd_calls.get(), 0);
        assert_eq!(io.e_state_calls.get(), 1);
    }
}

#[test]
fn e_classifier_unknown_after_key_stops_without_ocr_or_cd_claim() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.read_cd = Some(3.0);
    io.e_values(&[
        Some(ESkillReadiness::ready()),
        Some(ESkillReadiness::unknown()),
    ]);
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    execute_command(&mut io, &mut team, &script.commands[0], "", true).unwrap();
    assert_eq!(io.count("tap:45"), 1);
    assert_eq!(io.e_state_calls.get(), 2);
    assert_eq!(io.read_cd_calls.get(), 0);
    assert!(e_cd_ready("钟离"));
    assert!(io.actions().iter().any(|a| a.contains("CD 未确认")));
}

#[test]
fn q_initial_non_ready_has_zero_input() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    for state in [SkillCdState::Cooldown, SkillCdState::Unknown] {
        let mut io = MockFightIo::new(&["钟离"]);
        io.burst_values(&[state]);
        let mut avatar = Avatar::new("钟离", 1, -1.0);
        use_burst(&mut io, &mut avatar).unwrap();
        assert_eq!(io.count("tap:51"), 0);
    }
}

#[test]
fn q_unknown_after_key_stops_without_claiming_success() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.burst_values(&[SkillCdState::Ready, SkillCdState::Unknown]);
    let mut avatar = Avatar::new("钟离", 1, -1.0);
    use_burst(&mut io, &mut avatar).unwrap();
    assert_eq!(io.count("tap:51"), 1);
    assert!(avatar.skill_cd_seconds(Instant::now()) < 0.1);
    assert!(io.actions().iter().any(|a| a.contains("不确认成功")));
}

#[test]
fn q_cooldown_after_key_confirms_success_even_when_index_rect_remains() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.burst_values(&[SkillCdState::Ready, SkillCdState::Cooldown]);
    io.has_index_rect_seq.borrow_mut().push_back(true);
    let mut avatar = Avatar::new("钟离", 1, -1.0);
    use_burst(&mut io, &mut avatar).unwrap();
    assert_eq!(io.count("tap:51"), 1);
    // 放 Q 成功后等待 1500ms（含按下后 200ms），且绝不污染 E 技能 CD
    assert!(*io.total_sleep_ms.borrow() >= 1700);
    assert_eq!(avatar.skill_cd_seconds(Instant::now()), 0.0);
}

#[test]
fn swimming_recovery_uses_typed_retry_error() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["钟离"]);
    io.swimming = true;
    let script = parse_context("钟离 e", false, None).unwrap();
    let mut team = vec![Avatar::new("钟离", 1, -1.0)];
    let err = execute_command(&mut io, &mut team, &script.commands[0], "", true).unwrap_err();
    assert!(matches!(err, FightError::Swimming(_)));
    assert!(err.is_retry());
    assert_eq!(io.recover_swimming_calls.get(), 1);
    assert_eq!(io.count("tap:45"), 0);
}

#[test]
fn fast_check_triggers_between_avatars() {
    let _guard = E_CD_TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    clear_e_cd();
    let mut io = MockFightIo::new(&["甲快", "乙快", "丙快", "丁快"]);
    io.pixels = FINISH_PIXELS;
    // FastCheck：换人时若超过 CheckTime(0s) 即检查 → 第一次换人（甲快→乙快）就触发
    let script = parse_context("甲快 attack(0.05);乙快 e", false, None).unwrap();
    let mut finish = FinishDetectConfig::default();
    finish.fast_check_enabled = true;
    finish.check_time_seconds = 0.0;
    let param = FightParam {
        finish,
        ..no_pickup_param()
    };
    let result = run(&mut io, &param, &CombatScriptBag::single(script)).unwrap();
    assert_eq!(result.outcome, FightOutcome::Finished);
    // FastCheck 在甲快→乙快切换时触发一次 + 轮末一次
    assert!(io.count("tap:4C") >= 2);
}

#[test]
fn fight_vk_mapping_matches_csharp_defaults() {
    assert_eq!(fight_vk::ELEMENTAL_SKILL, 0x45);
    assert_eq!(fight_vk::ELEMENTAL_BURST, 0x51);
    assert_eq!(fight_vk::OPEN_PARTY_SETUP, 0x4C);
    assert_eq!(fight_vk::DROP, 0x58);
    assert_eq!(fight_vk::switch_member(1), 0x31);
    assert_eq!(fight_vk::switch_member(5), 0x35);
    assert_eq!(fight_vk::switch_member(6), 0);
}
