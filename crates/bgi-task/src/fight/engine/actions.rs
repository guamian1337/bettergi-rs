#[allow(unused_imports)]
use super::*;

// ---------------------------------------------------------------------------
// 指令执行（CombatCommand.Execute 移植）
// ---------------------------------------------------------------------------

/// 判断未指定角色名的指令是否需要查询角色元数据（技能 CD / 重击特判）。
/// 纯键鼠/移动/等待宏在无 HUD 界面（如大炮、机关过场）同样应直接执行，不依赖队伍栏识图。
fn command_needs_avatar(command: &CombatCommand) -> bool {
    match command.method {
        CombatMethod::Skill | CombatMethod::Burst | CombatMethod::Charge => true,
        CombatMethod::KeyPress | CombatMethod::KeyUp => command
            .args
            .first()
            .and_then(|k| parse_vk_name(k))
            .is_some_and(|vk| vk == fight_vk::ELEMENTAL_SKILL),
        _ => false,
    }
}

/// 判断整段战斗脚本是否需要队伍识别。
/// 仅包含未指定角色名的纯键鼠/移动/等待宏（如 `wait(6.5)`、`keypress(f)`）时无需识图。
pub fn script_needs_team(script: &CombatScript) -> bool {
    script
        .commands
        .iter()
        .any(|cmd| cmd.name != CURRENT_AVATAR_NAME || command_needs_avatar(cmd))
}

/// 执行单条命令。`fight_status=true` 时 Switch 失败会触发脱困（战斗态语义）。
pub fn execute_command(
    io: &mut dyn FightIo,
    avatars: &mut [Avatar],
    command: &CombatCommand,
    last_command_name: &str,
    fight_status: bool,
) -> Result<(), FightError> {
    if command.name == CURRENT_AVATAR_NAME {
        if command_needs_avatar(command) && !avatars.is_empty() {
            let active = active_avatar_index_with_retry(io);
            let idx = if active >= 1 && (active as usize) <= avatars.len() {
                active as usize - 1
            } else {
                0
            };
            return execute_avatar_method(io, &mut avatars[idx], command, fight_status);
        }
        let mut anon = Avatar::new(CURRENT_AVATAR_NAME, 1, -1.0);
        return execute_avatar_method(io, &mut anon, command, fight_status);
    }

    let Some(target_index) = avatars
        .iter()
        .position(|avatar| avatar.name == command.name)
    else {
        io.log(
            L::Warn,
            format!("队伍中不存在角色 {}，跳过该角色的战斗命令", command.name),
        );
        return Ok(());
    };

    // 与 C# 一致：角色变化时切人；同一角色的宏命令不得再次按 X+数字键。
    if last_command_name != command.name || !command.method.is_macro() {
        switch_avatar(io, &mut avatars[target_index], fight_status)?;
    }

    execute_avatar_method(io, &mut avatars[target_index], command, fight_status)
}

/// -2 是编号框刷新信号：有限重试且不输入；耗尽后仍返回 Unknown 语义。
pub(super) fn active_avatar_index_with_retry(io: &mut dyn FightIo) -> i32 {
    const RETRIES: usize = 3;
    let mut active = io.active_avatar_index();
    for _ in 1..RETRIES {
        if active != -2 {
            break;
        }
        io.sleep_ms(100);
        active = io.active_avatar_index();
    }
    active
}

/// `CombatCommand.Execute(Avatar)`。
pub(super) fn execute_avatar_method(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    command: &CombatCommand,
    _fight_status: bool,
) -> Result<(), FightError> {
    match command.method {
        CombatMethod::Skill => {
            let hold = command.has_arg("hold");
            let wait = command.has_arg("wait");
            let fast = command.has_arg("fast");
            use_skill_with_options(io, avatar, hold, wait, fast);
        }
        CombatMethod::Burst => {
            use_burst(io, avatar)?;
        }
        CombatMethod::Attack => {
            let ms = if command.args.is_empty() {
                0
            } else {
                (command.arg_seconds(0)? * 1000.0) as i64
            };
            attack(io, ms);
        }
        CombatMethod::Charge => {
            let ms = if command.args.is_empty() {
                1000
            } else {
                let v = (command.arg_seconds(0)? * 1000.0) as i64;
                if v == 0 { 1000 } else { v }
            };
            charge_for_avatar(io, &avatar.name, ms);
        }
        CombatMethod::Wait => {
            let ms = (command.arg_seconds(0)? * 1000.0) as u64;
            // 宏等待不可被取消中断（C# Sleep(ms) 无 ct）
            io.sleep_ms(ms);
        }
        CombatMethod::Ready => {
            ready(io);
        }
        CombatMethod::Check => {
            // check 在主循环/调度层处理
        }
        CombatMethod::Walk => {
            let dir = command.args[0].to_lowercase();
            let ms = (command.arg_seconds(1)? * 1000.0) as u64;
            walk(io, &dir, ms);
        }
        CombatMethod::W | CombatMethod::A | CombatMethod::S | CombatMethod::D => {
            let dir = match command.method {
                CombatMethod::W => "w",
                CombatMethod::A => "a",
                CombatMethod::S => "s",
                CombatMethod::D => "d",
                _ => unreachable!(),
            };
            let ms = (command.arg_seconds(0)? * 1000.0) as u64;
            walk(io, dir, ms);
        }
        CombatMethod::Dash => {
            let ms = if command.args.is_empty() {
                200
            } else {
                (command.arg_seconds(0)? * 1000.0) as u64
            };
            io.mouse_right_down();
            io.sleep_ms(ms); // 冲刺不能被取消
            io.mouse_right_up();
        }
        CombatMethod::Jump => {
            io.key_tap(fight_vk::JUMP, 40);
        }
        CombatMethod::MouseDown => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => io.mouse_right_down(),
                "middle" => {}
                _ => io.mouse_left_down(),
            }
        }
        CombatMethod::MouseUp => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => io.mouse_right_up(),
                "middle" => {}
                _ => io.mouse_left_up(),
            }
        }
        CombatMethod::Click => {
            let button = command.args.first().map(String::as_str).unwrap_or("left");
            match button {
                "right" => {
                    io.mouse_right_down();
                    io.sleep_ms(40);
                    io.mouse_right_up();
                }
                "middle" => io.mouse_middle_click(),
                _ => io.mouse_left_click(),
            }
        }
        CombatMethod::MoveBy => {
            let x = command.arg_i64(0)? as i32;
            let y = command.arg_i64(1)? as i32;
            io.mouse_move_rel(x, y);
        }
        CombatMethod::KeyDown => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_down();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_down();
            } else {
                io.key_down(vk);
            }
        }
        CombatMethod::KeyUp => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_up();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_up();
            } else {
                io.key_up(vk);
            }
            if vk == fight_vk::ELEMENTAL_SKILL {
                try_trigger_e_cd_check(io, avatar);
            }
        }
        CombatMethod::KeyPress => {
            let vk = parse_vk_name(&command.args[0])
                .ok_or_else(|| format!("按键名 {} 不合法", command.args[0]))?;
            if vk == fight_vk::NORMAL_ATTACK {
                io.mouse_left_click();
            } else if vk == fight_vk::SPRINT_MOUSE {
                io.mouse_right_down();
                io.sleep_ms(40);
                io.mouse_right_up();
            } else {
                // 对齐 C# Avatar.KeyPress -> InputBuilder.AddKeyPress：0ms 瞬发，避免大炮等高频 keypress 序列累积超时断电。
                io.key_tap(vk, 0);
            }
            if vk == fight_vk::ELEMENTAL_SKILL {
                try_trigger_e_cd_check(io, avatar);
            }
        }
        CombatMethod::Scroll => {
            let notches = command.arg_i64(0)? as i32;
            io.mouse_wheel(notches);
        }
        CombatMethod::Round => {
            // 回合标记
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Avatar 行为（Avatar.cs 移植）
// ---------------------------------------------------------------------------

/// `ThrowWhenDefeated`：切人/放Q前的复活与游泳检查。Err 上抛中止战斗。
pub(super) fn throw_when_defeated(io: &mut dyn FightIo) -> Result<(), FightError> {
    if io.is_in_revive_prompt() {
        const MESSAGE: &str = "检测到复苏界面，存在角色被击败，前往七天神像复活";
        io.log(L::Warn, MESSAGE.to_string());
        io.key_tap(fight_vk::ESC, 40); // 关闭复苏界面
        io.sleep_ms(600);
        io.tp_for_recover()
            .map_err(|error| FightError::Revive(format!("{MESSAGE}；恢复失败：{error}")))?;
        return Err(FightError::Revive(MESSAGE.to_string()));
    }
    if io.swimming_confirm() {
        // C# Avatar.cs:157-163：二次确认（延迟 800ms 后重检，避免同帧误判）
        io.sleep_ms(800);
        if !io.swimming_confirm() {
            return Ok(());
        }
        const MESSAGE: &str = "战斗过程检测到游泳，前往七天神像重试";
        io.log(L::Warn, MESSAGE.to_string());
        io.recover_swimming()
            .map_err(|error| FightError::Swimming(format!("{MESSAGE}；恢复失败：{error}")))?;
        return Err(FightError::Swimming(MESSAGE.to_string()));
    }
    Ok(())
}

/// `SimulateSwitchAction`：先按 X（Drop）再按对应数字键。
pub(super) fn simulate_switch_action(io: &mut dyn FightIo, index: usize) {
    io.key_tap(fight_vk::DROP, 40); // 反正会重试就不等落地了
    let vk = fight_vk::switch_member(index);
    if vk != 0 {
        io.key_tap(vk, 40);
    }
}

pub fn switch_avatar(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    fight_status: bool,
) -> Result<(), FightError> {
    const ATTEMPTS: u32 = 30;
    io.log(
        L::Info,
        format!(
            "[切人] target={} index={} status=Start max_attempts={ATTEMPTS}",
            avatar.name, avatar.index
        ),
    );
    for attempt in 1..=ATTEMPTS {
        if io.is_cancelled() {
            return Ok(());
        }
        throw_when_defeated(io)?;
        // -1/-2 不阻止命名目标切人；-2 只做有限无输入重试。
        let active = active_avatar_index_with_retry(io);
        if active == avatar.index as i32 {
            io.log(
                L::Info,
                format!(
                    "[切人] target={} index={} result=Success round={attempt} switch_rounds={} active={active}",
                    avatar.name,
                    avatar.index,
                    attempt - 1
                ),
            );
            return Ok(());
        }
        simulate_switch_action(io, avatar.index);
        if attempt == 11 && fight_status {
            perform_unstuck(io, avatar.index);
        }
        io.sleep_ms(250);
        // 必须验证最后一次输入，30 次耗尽后不得继续 E/Q/攻击。
        let active = io.active_avatar_index();
        if active == avatar.index as i32 {
            io.log(
                L::Info,
                format!(
                    "[切人] target={} index={} result=Success round={attempt} switch_rounds={attempt} active={active}",
                    avatar.name, avatar.index
                ),
            );
            return Ok(());
        }
    }
    io.log(
        L::Error,
        format!(
            "[切人] target={} result=Failed attempts={ATTEMPTS}",
            avatar.name
        ),
    );
    io.record_combat_failure("switch_failed", &avatar.name);
    Err(FightError::Switch {
        name: avatar.name.clone(),
        attempts: ATTEMPTS,
    })
}

/// `TrySwitch(tryTimes)`：有限次数切换，成功返回 true；恢复类错误仍按类型上抛。
pub fn try_switch(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    try_times: u32,
    fight_status: bool,
) -> Result<bool, FightError> {
    for attempt in 1..=try_times {
        if io.is_cancelled() {
            return Ok(false);
        }
        throw_when_defeated(io)?;
        if active_avatar_index_with_retry(io) == avatar.index as i32 {
            return Ok(true);
        }
        if attempt == 10 && fight_status {
            perform_unstuck(io, avatar.index);
        }
        simulate_switch_action(io, avatar.index);
        io.sleep_ms(250);
        if io.active_avatar_index() == avatar.index as i32 {
            return Ok(true);
        }
    }
    if try_times == 4 {
        io.log(L::Warn, "切换角色失败，最后一次尝试".to_string());
    }
    io.log(L::Warn, format!("切换角色失败:{}", avatar.name));
    Ok(false)
}

/// `PerformUnstuckAction`：跳跃 → 随机方向按住+切人 → 攻击 → 释放。
pub(super) fn perform_unstuck(io: &mut dyn FightIo, index: usize) {
    // 简易伪随机（无 rand 依赖）：由时钟派生
    let seed = Instant::now().elapsed().subsec_nanos() as usize;
    const DIRECTIONS: [u16; 4] = [
        fight_vk::MOVE_FORWARD,
        fight_vk::MOVE_BACKWARD,
        fight_vk::MOVE_LEFT,
        fight_vk::MOVE_RIGHT,
    ];
    let vk = DIRECTIONS[seed % 4];
    io.log(L::Warn, "切换角色卡住，执行脱困".to_string());
    io.key_tap(fight_vk::JUMP, 40);
    io.sleep_ms(200);
    io.key_down(vk);
    simulate_switch_action(io, index);
    io.sleep_ms(1000);
    io.mouse_left_click();
    io.release_all_keys();
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum ECdObservation {
    Ready,
    Cooldown(f64),
    CooldownUnknown,
    Unknown,
}

fn apply_e_classification(
    avatar: &mut Avatar,
    config: &crate::fight::avatar::CombatAvatar,
    readiness: ESkillReadiness,
) -> ECdObservation {
    match readiness.state {
        SkillCdState::Ready => {
            avatar.clear_ocr_cd();
            ECdObservation::Ready
        }
        SkillCdState::Cooldown => {
            let max_cd = config.skill_cd.max(config.skill_hold_cd).max(0.0);
            match readiness.cd_seconds {
                Some(cd) if cd.is_finite() && cd > 0.0 && cd <= max_cd => {
                    avatar.set_ocr_cd(Instant::now(), cd);
                    record_e_cd(&avatar.name, cd);
                    ECdObservation::Cooldown(cd)
                }
                _ => ECdObservation::CooldownUnknown,
            }
        }
        SkillCdState::Unknown => ECdObservation::Unknown,
    }
}

/// 分类开启时 Unknown 不回退 OCR；关闭时才走原有 OCR 校验/记录路径。
fn observe_e_cd(io: &mut dyn FightIo, avatar: &mut Avatar) -> (ECdObservation, bool) {
    let Some(config) = avatar.config().cloned() else {
        return (ECdObservation::Unknown, false);
    };
    if let Some(readiness) = io.read_e_skill_state(&config) {
        return (apply_e_classification(avatar, &config, readiness), true);
    }

    let observation = match io.read_skill_cd(&config) {
        // 关闭分类器时保持旧契约：0 < cd <= skillCD 才记录。
        Some(cd) if cd.is_finite() && cd > 0.0 && cd <= config.skill_cd => {
            avatar.set_ocr_cd(Instant::now(), cd);
            record_e_cd(&avatar.name, cd);
            ECdObservation::Cooldown(cd)
        }
        _ => ECdObservation::Unknown,
    };
    (observation, false)
}

/// E 技能 CD 读取 + 合法性校验 + 记录（`ReadSkillCdByOcr` 契约）。
pub(super) fn read_and_record_e_cd(io: &mut dyn FightIo, avatar: &mut Avatar) -> f64 {
    match observe_e_cd(io, avatar).0 {
        ECdObservation::Cooldown(cd) => cd,
        _ => 0.0,
    }
}

/// `UseSkill(hold)`：E 按键 + 0.2s 内 35ms 轮询 CD + 超时补检 + 兜底。
pub fn use_skill(io: &mut dyn FightIo, avatar: &mut Avatar, hold: bool) {
    use_skill_with_options(io, avatar, hold, false, false);
}

pub(super) fn use_skill_with_options(
    io: &mut dyn FightIo,
    avatar: &mut Avatar,
    hold: bool,
    wait: bool,
    fast: bool,
) {
    if io.is_cancelled() {
        return;
    }

    // 显式差异说明（与 C# Avatar.UseSkill 对比）：
    // Rust 在开启 E 分类器时，先做一次三态门禁（Unknown/Cooldown 不按键），确保 fail-closed 不乱按；
    // 关闭分类器时完全遵循 C# 原版时序（fast/wait 走本地 CD 推算，首帧不做 OCR，先按 E 再轮询 CD）。
    let (initial, classified) = match avatar.config().cloned() {
        Some(config) => match io.read_e_skill_state(&config) {
            Some(readiness) => (apply_e_classification(avatar, &config, readiness), true),
            None => (ECdObservation::Unknown, false),
        },
        None => (ECdObservation::Unknown, false),
    };
    if classified {
        match initial {
            ECdObservation::Ready => {}
            ECdObservation::Cooldown(cd) => {
                io.log(
                    L::Info,
                    format!("{} 元素战技冷却中（{cd:.2} 秒），跳过释放", avatar.name),
                );
                return;
            }
            ECdObservation::CooldownUnknown => {
                io.log(
                    L::Info,
                    format!("{} 元素战技冷却中（秒数未知），跳过释放", avatar.name),
                );
                return;
            }
            ECdObservation::Unknown => {
                io.log(
                    L::Warn,
                    format!("{} 元素战技就绪状态未知，跳过释放", avatar.name),
                );
                return;
            }
        }
    } else if fast {
        if !avatar.skill_ready(Instant::now()) {
            return;
        }
    } else if wait {
        wait_skill_cd(io, avatar);
    }

    // 角色特化 E 技能分派（C# AvatarSpecialActions.cs:132-133, 170-203）
    if hold && execute_specialized_use_skill(io, &avatar.name) {
        return;
    }

    if hold {
        io.key_down(fight_vk::ELEMENTAL_SKILL);
        io.sleep_ms(1000); // C# KeyType.Hold = down + 1000ms + up
        io.key_up(fight_vk::ELEMENTAL_SKILL);
    } else {
        io.key_tap(fight_vk::ELEMENTAL_SKILL, 40);
    }

    // 0.2 秒内循环检测 CD，直到识别到或超时
    let deadline = Instant::now() + Duration::from_millis(200);
    let mut observation = ECdObservation::Unknown;
    let mut classifier_used = classified;
    while matches!(observation, ECdObservation::Unknown) && Instant::now() < deadline {
        io.sleep_ms(35);
        let (next, next_classified) = observe_e_cd(io, avatar);
        classifier_used |= next_classified;
        observation = next;
        // 分类 Unknown 是确定的不确定信号，立即停止，不继续 OCR 或按键。
        if next_classified && observation == ECdObservation::Unknown {
            break;
        }
    }
    // 慢速设备兜底：仅未参与分类时超时后再补检一次。
    if observation == ECdObservation::Unknown && !classifier_used {
        let (next, next_classified) = observe_e_cd(io, avatar);
        classifier_used |= next_classified;
        observation = next;
    }
    let mut recorded_cd = match observation {
        ECdObservation::Cooldown(cd) => cd,
        ECdObservation::Ready | ECdObservation::CooldownUnknown | ECdObservation::Unknown => 0.0,
    };
    if recorded_cd <= 0.0 && !classifier_used {
        recorded_cd = apply_e_cd_fallback(&avatar.name);
    }

    avatar.record_skill_used(Instant::now());
    if recorded_cd > 0.0 {
        io.log(
            L::Info,
            format!(
                "{} {}元素战技，cd:{} 秒",
                avatar.name,
                if hold { "长按" } else { "点按" },
                (recorded_cd * 100.0).round() / 100.0
            ),
        );
    } else {
        io.log(L::Warn, format!("{} 战技释放后 CD 未确认", avatar.name));
    }
}

/// `UseBurst()`：仅 Ready 时输入；按键后 Unknown 立即停止且不记录成功。
pub fn use_burst(io: &mut dyn FightIo, avatar: &mut Avatar) -> Result<(), FightError> {
    match io.burst_state() {
        SkillCdState::Ready => {}
        SkillCdState::Cooldown => {
            io.log(
                L::Info,
                format!("{} 元素爆发未就绪（冷却中或能量不足），跳过释放", avatar.name),
            );
            return Ok(());
        }
        SkillCdState::Unknown => {
            io.log(
                L::Warn,
                format!("{} 元素爆发就绪状态未知，跳过释放", avatar.name),
            );
            return Ok(());
        }
    }
    for _ in 0..10 {
        if io.is_cancelled() {
            return Ok(());
        }
        io.key_tap(fight_vk::ELEMENTAL_BURST, 40);
        io.sleep_ms(200);
        throw_when_defeated(io)?;
        // 按键后先读取三态，Unknown 在任何其他成功信号之前终止。
        match io.burst_state() {
            SkillCdState::Unknown => {
                io.log(
                    L::Warn,
                    format!(
                        "{} 元素爆发释放后状态未知，停止重试且不确认成功",
                        avatar.name
                    ),
                );
                return Ok(());
            }
            // 四星角色没有大招动画时，进 CD 也可确认释放成功（不修改 E 技能的 last_skill_at，对齐 C# Avatar.UseBurst）。
            SkillCdState::Cooldown => {
                io.sleep_ms(1500);
                return Ok(());
            }
            SkillCdState::Ready => {}
        }
        if !io.has_any_index_rect() {
            // 找不到角色编号块且分类未给出 Unknown，视为技能释放成功。
            io.sleep_ms(1500);
            return Ok(());
        }
    }
    Ok(())
}

/// `Attack(ms)`：while ms>=0 { 左键; ms-=200; sleep 200 }。
pub fn attack(io: &mut dyn FightIo, mut ms: i64) {
    while ms >= 0 {
        if io.is_cancelled() {
            return;
        }
        io.mouse_left_click();
        ms -= 200;
        io.sleep_ms(200);
    }
}

/// `Charge(ms)`：默认 1000ms 左键按住（不可取消）。
pub fn charge(io: &mut dyn FightIo, ms: i64) {
    io.mouse_left_down();
    io.sleep_ms(ms.max(0) as u64);
    io.mouse_left_up();
}

/// 角色特化 UseSkill（`AvatarSpecialActions.ExecuteUseSkillSpecialized`）：
/// 纳西妲长 E 旋转扫码 / 坎蒂丝长 E 3 秒。
pub(super) fn execute_specialized_use_skill(io: &mut dyn FightIo, name: &str) -> bool {
    match name {
        "纳西妲" => {
            io.key_down(fight_vk::ELEMENTAL_SKILL);
            io.sleep_ms(300);
            for _ in 0..10 {
                if io.is_cancelled() {
                    break;
                }
                io.mouse_move_rel(1000, 0);
                io.sleep_ms(50);
            }
            io.sleep_ms(300);
            io.key_up(fight_vk::ELEMENTAL_SKILL);
            true
        }
        "坎蒂丝" => {
            io.key_down(fight_vk::ELEMENTAL_SKILL);
            io.sleep_ms(3000);
            io.key_up(fight_vk::ELEMENTAL_SKILL);
            true
        }
        _ => false,
    }
}

/// 角色特化 Charge（`AvatarSpecialActions.ExecuteChargeSpecialized`）：
/// 那维莱特高速旋转 / 恰斯卡分段变速旋转 / 桑多涅血条追踪 + 红温特征评分。
pub(super) fn charge_for_avatar(io: &mut dyn FightIo, name: &str, mut ms: i64) {
    match name {
        "那维莱特" => {
            let dpi = io.dpi_scale();
            io.mouse_left_down();
            while ms >= 0 && !io.is_cancelled() {
                io.mouse_move_rel((1000.0 * dpi) as i32, 0);
                ms -= 50;
                io.sleep_ms(50);
            }
            io.mouse_left_up();
        }
        "恰斯卡" => {
            let dpi = io.dpi_scale();
            io.mouse_left_down();
            let mut tick: i32 = -4;
            while ms >= 0 && !io.is_cancelled() {
                const LOWSPEED: f64 = 0.7;
                const HIGHSPEED: f64 = 50.0;
                let (rate_x, rate_y) = if tick < 3 {
                    (HIGHSPEED, HIGHSPEED * 0.23)
                } else if tick < 40 {
                    (LOWSPEED * 0.7, 0.0)
                } else if tick < 43 {
                    (HIGHSPEED, HIGHSPEED * 0.4)
                } else if tick < 70 {
                    (LOWSPEED * 0.9, 0.0)
                } else if tick < 73 {
                    (HIGHSPEED, HIGHSPEED)
                } else {
                    (LOWSPEED, 0.0)
                };
                io.mouse_move_rel(
                    (rate_x * 50.0 * dpi) as i32,
                    (rate_y * 50.0 * dpi) as i32,
                );
                tick = (tick + 1) % 100;
                io.sleep_ms(25);
                ms -= 25;
            }
            io.mouse_left_up();
        }
        "桑多涅" => {
            let dpi = io.dpi_scale();
            let (cw, ch) = io.viewport_size();
            let pre_aim_x = cw / 2;
            let pre_aim_y = (ch as f64 * (480.0 / 1080.0)) as i32;
            io.mouse_left_down();
            let start = Instant::now();
            let max_dur = Duration::from_millis(ms.max(0) as u64);
            let mut last_seen: Option<Instant> = None;
            let mut overheat_count: u32 = 0;
            while !io.is_cancelled() && start.elapsed() < max_dur {
                if start.elapsed() >= Duration::from_secs(3) {
                    if io.is_sandrone_overheated() {
                        overheat_count += 1;
                        if overheat_count >= 3 {
                            io.log(
                                L::Info,
                                "桑多涅重击特化：连续 3 次检测到红温状态，提前退出".to_string(),
                            );
                            break;
                        }
                    } else {
                        overheat_count = 0;
                    }
                }
                let bars = io.find_blood_bars();
                if let Some(&(bx, by, bw, bh)) = bars.iter().min_by_key(|&&(x, y, w, h)| {
                    ((x + w / 2) - pre_aim_x).abs() + ((y + h / 2) - pre_aim_y).abs()
                }) {
                    last_seen = Some(Instant::now());
                    let ox = (bx + bw / 2) - pre_aim_x;
                    let oy = (by + bh / 2) - pre_aim_y;
                    io.mouse_move_rel(
                        (ox as f64 * 0.35 * dpi) as i32,
                        (oy as f64 * 0.25 * dpi) as i32,
                    );
                } else {
                    if last_seen.unwrap_or(start).elapsed() >= Duration::from_millis(1500) {
                        io.log(
                            L::Info,
                            "桑多涅重击特化：超过1.5秒未找到目标，提前退出".to_string(),
                        );
                        break;
                    }
                    if last_seen.is_none_or(|t| t.elapsed() >= Duration::from_millis(500)) {
                        io.mouse_move_rel((1000.0 * dpi) as i32, 0);
                    }
                }
                io.sleep_ms(50);
            }
            io.mouse_left_up();
        }
        _ => charge(io, ms),
    }
}

/// `Walk(key, ms)`：w/a/s/d 按住行走（不可取消）。
pub fn walk(io: &mut dyn FightIo, key: &str, ms: u64) {
    let vk = match key {
        "w" => fight_vk::MOVE_FORWARD,
        "s" => fight_vk::MOVE_BACKWARD,
        "a" => fight_vk::MOVE_LEFT,
        "d" => fight_vk::MOVE_RIGHT,
        _ => return,
    };
    io.key_down(vk);
    io.sleep_ms(ms);
    io.key_up(vk);
}

/// `Ready()`：等"任意角色编号块"重新出现（Q 动画结束同步）。
pub fn ready(io: &mut dyn FightIo) {
    io.sleep_ms(10);
    for _ in 0..20 {
        if io.is_cancelled() {
            return;
        }
        if io.has_any_index_rect() {
            return;
        }
        io.sleep_ms(150);
    }
}

/// `WaitSkillCd()`：E 未就绪时同步等待剩余 CD + 0.2s。
pub fn wait_skill_cd(io: &mut dyn FightIo, avatar: &mut Avatar) {
    let now = Instant::now();
    if avatar.skill_ready(now) {
        return;
    }
    let cd = avatar.skill_cd_seconds(now);
    io.sleep_ms(((cd + 0.2) * 1000.0).ceil() as u64);
}

/// `TryTriggerESkillCdCheck`：KeyUp/KeyPress 为 E 时同步检测 CD（最多 4 次 × 100ms）。
pub(super) fn try_trigger_e_cd_check(io: &mut dyn FightIo, avatar: &mut Avatar) {
    let mut observation = ECdObservation::Unknown;
    let mut classifier_used = false;
    for attempt in 0..4 {
        let (next, classified) = observe_e_cd(io, avatar);
        classifier_used |= classified;
        observation = next;
        if observation != ECdObservation::Unknown || classifier_used {
            break;
        }
        if attempt < 3 {
            io.sleep_ms(100);
        }
    }
    let mut cd = match observation {
        ECdObservation::Cooldown(cd) => cd,
        ECdObservation::Ready | ECdObservation::CooldownUnknown | ECdObservation::Unknown => 0.0,
    };
    if cd <= 0.0 && !classifier_used {
        cd = apply_e_cd_fallback(&avatar.name);
    }
    if cd > 0.0 {
        io.log(
            L::Info,
            format!(
                "{} 元素战技，cd:{} 秒",
                avatar.name,
                (cd * 100.0).round() / 100.0
            ),
        );
    } else {
        io.log(L::Warn, format!("{} 战技cd未更新", avatar.name));
    }
}
