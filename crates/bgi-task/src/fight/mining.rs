//! 挖矿与聚集材料的预置动作串（移植 C# `MiningHandler._miningActions` 与
//! `PickUpCollectHandler.PickUpActions`）。
//!
//! 每条以 `角色名 动作串` 形式给出，解析走 [`super::parser::parse_context`]，
//! 执行走 [`super::engine::execute_once`]（单遍、无结束检测）。

/// 挖矿动作（按队伍命中顺序取第一条命中的执行）。
pub const MINING_ACTIONS: &[&str] = &[
    "莉奈娅 moveby(0,2000),wait(0.5),charge(0.6),wait(0.5),click(middle),wait(0.1)",
    "爱诺 attack(0.8)",
    "诺艾尔 attack(1.25)",
    "玛薇卡 attack(0.20),j,wait(0.5),attack(0.6)",
    "迪希雅 attack(0.6),mousedown,wait(2.1),mouseup,j",
    "娜维娅 attack(1.25)",
    "辛焱 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "重云 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "荒泷一斗 attack(0.1),charge(1.9),j,wait(0.5),attack(0.2)",
    "基尼奇 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "菲米尼 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "卡维 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "优菈 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "嘉明 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "多莉 attack(2.0)",
    "北斗 attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8),attack(0.28),jump,wait(0.8)",
    "早柚 attack(0.23),j,wait(0.6),attack(0.23),j,wait(0.6),attack(0.23),j,wait(0.6),attack(0.23),j,wait(0.6)",
    "迪卢克 charge(3.15),j",
    "坎蒂丝 e(hold,wait)",
    "雷泽 e(hold,wait)",
    "凝光 attack(4.0)",
    "钟离 e(hold,wait)",
];

/// 聚集材料动作（`PickUpCollectHandler.PickUpActions`）。
/// 命名规则：`角色-动作 参数串`；`角色` 为 "-" 前的基础角色名。
pub const PICK_UP_ACTIONS: &[&str] = &[
    "枫原万叶-长E attack(0.08),keydown(E),wait(0.8),keyup(E),attack(0.5)",
    "枫原万叶-短E attack(0.08),keydown(E),wait(0.47),keyup(E),attack(0.5)",
    "琴-短E wait(0.1),keydown(E),wait(0.4),moveby(1000,0),wait(0.2),moveby(1000,0),wait(0.2),moveby(1000,0),wait(0.2),moveby(1000,-3500),wait(1.8),keyup(E),wait(0.3),click(middle)",
    "琴-长E wait(0.1),click(middle),keydown(E),click(middle),wait(0.4),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),wait(0.1),moveby(500,0),moveby(1000,3500),wait(1.8),keyup(E),wait(0.3),click(middle),wait(0.3)",
];

/// 从动作名提取基础角色名（第一个 `-` 之前）。
pub fn base_character_name(full_action_name: &str) -> &str {
    match full_action_name.find('-') {
        Some(idx) if idx > 0 => &full_action_name[..idx],
        _ => full_action_name,
    }
}

/// `PickUpActions` 中出现过的基础角色名集合（保持顺序）。
pub fn pick_up_character_names() -> Vec<&'static str> {
    let mut names: Vec<&'static str> = Vec::new();
    for action in PICK_UP_ACTIONS {
        let name = action.split(' ').next().unwrap_or("");
        let base = base_character_name(name);
        if !base.is_empty() && !names.contains(&base) {
            names.push(base);
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fight::parser::parse_context;

    #[test]
    fn mining_actions_parse() {
        for action in MINING_ACTIONS {
            let script = parse_context(action, true, None)
                .unwrap_or_else(|e| panic!("挖矿动作解析失败: {action}: {e}"));
            assert!(!script.commands.is_empty());
        }
    }

    #[test]
    fn pick_up_actions_parse() {
        for action in PICK_UP_ACTIONS {
            let script = parse_context(action, true, None)
                .unwrap_or_else(|e| panic!("聚集动作解析失败: {action}: {e}"));
            assert!(!script.commands.is_empty());
        }
    }

    #[test]
    fn base_character_names() {
        assert_eq!(base_character_name("琴-长E"), "琴");
        assert_eq!(base_character_name("枫原万叶-短E"), "枫原万叶");
        assert_eq!(pick_up_character_names(), vec!["枫原万叶", "琴"]);
    }
}
