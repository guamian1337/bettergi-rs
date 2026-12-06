use super::*;
use crate::fight::io::{FightIo, FightLogLevel, SkillCdState, TeamRecognition};

struct MockJsonIo {
    team: Vec<String>,
    active: i32,
    q_ready: Vec<usize>,
    low_hp: bool,
    finish_after_checks: usize,
    checks: usize,
    executed_logs: Vec<String>,
}

impl FightIo for MockJsonIo {
    fn recognize_team(&mut self) -> Result<TeamRecognition, String> {
        Ok(TeamRecognition::from_names(&self.team))
    }
    fn active_avatar_index(&mut self) -> i32 {
        self.active
    }
    fn is_background_burst_ready(&mut self, slot: usize) -> bool {
        self.q_ready.contains(&slot)
    }
    fn burst_state(&mut self) -> SkillCdState {
        if self.active > 0 && self.q_ready.contains(&(self.active as usize)) {
            SkillCdState::Ready
        } else {
            SkillCdState::Cooldown
        }
    }
    fn is_current_avatar_low_hp(&mut self) -> bool {
        self.low_hp
    }
    fn log(&mut self, _level: FightLogLevel, message: String) {
        self.executed_logs.push(message);
    }
    fn sleep_ms(&mut self, _ms: u64) {}
    fn party_progress_pixels(&mut self) -> Option<[(u8, u8, u8); 2]> {
        self.checks += 1;
        if self.checks >= self.finish_after_checks {
            // 匹配白块 + 黄条 → 编队界面打开 → 判定战斗结束
            Some([(255, 255, 255), (0, 200, 255)])
        } else {
            Some([(0, 0, 0), (0, 0, 0)])
        }
    }
}

#[test]
fn parses_json_strategy_and_validates_action_names() {
    let json = r#"{
        "info": { "name": "芙芙测试", "author": "bgi", "preActions": [] },
        "actions": [
            {
                "name": "芙芙-e-开场",
                "character": "芙宁娜",
                "action": "e,wait(0.2)",
                "condition": { "expression": "since(芙芙-e-开场) > 10 && in-party(芙宁娜)" },
                "index": 1,
                "morePriorities": [
                    { "expression": "t < 2", "priority": 0 }
                ]
            }
        ]
    }"#;
    let strategy = parse_json_strategy(json).expect("合法 JSON 策略应解析成功");
    assert_eq!(strategy.info.name, "芙芙测试");
    assert_eq!(strategy.actions.len(), 1);
    assert_eq!(strategy.actions[0].more_priorities.len(), 1);

    // 动作名不能与内置函数同名或含非法字符
    let bad = r#"{
        "info": { "name": "坏策略" },
        "actions": [{ "name": "q-ready", "character": "芙宁娜", "action": "q", "index": 1 }]
    }"#;
    assert!(parse_json_strategy(bad).is_err());
}

#[test]
fn condition_evaluator_handles_hyphenated_names_and_operators() {
    let mut io = MockJsonIo {
        team: vec!["芙宁娜".into(), "那维莱特".into()],
        active: 1,
        q_ready: vec![1],
        low_hp: true,
        finish_after_checks: 99,
        checks: 0,
        executed_logs: Vec::new(),
    };
    let mut ev = ConditionEvaluator::new(
        vec![(1, "芙宁娜".into()), (2, "那维莱特".into())],
        &["芙芙-e-开场".into()],
    );
    ev.set_active_slot(Some(1));
    assert!(ev.evaluate(&mut io, "q-ready() && low-hp() && onfield()", 1, "芙宁娜", "芙芙-e-开场"));
    assert!(ev.evaluate(&mut io, "since(芙芙-e-开场) > 5 && count(芙芙-e-开场) = 0", 1, "芙宁娜", "芙芙-e-开场"));
    assert!(ev.evaluate(&mut io, "min(10, 3) + max(1, 4) = 7", 1, "芙宁娜", "芙芙-e-开场"));
    assert!(!ev.evaluate(&mut io, "since(不存在的动作) > 1", 1, "芙宁娜", "芙芙-e-开场"));

    ev.update_last_exec_time(1, "芙芙-e-开场");
    assert!(ev.evaluate(&mut io, "count(芙芙-e-开场) = 1 && since() < 5", 1, "芙宁娜", "芙芙-e-开场"));
}
