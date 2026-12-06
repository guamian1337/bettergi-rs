#[allow(unused_imports)]
use crate::commands::*;
use super::DispatchCtx;

#[allow(unused_variables)]
pub(super) async fn try_handle(
    cmd: CoreCommand,
    ctx: &mut DispatchCtx<'_>,
) -> Result<Option<CoreCommand>, String> {
    let DispatchCtx {
        snapshot,
        raw_hub,
        capturer,
        pool,
        frame_seq,
        dbg_seq,
        pace,
        cv_ocr,
        trigger_runtime,
        active_pathing,
        next_task_id,
        pathing_tx,
        core,
    } = ctx;
    let res: Result<(), String> = match cmd {
        CoreCommand::ProbeMiniMapCv => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_minimap,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[小地图测试] pos=({:?}, {:?}) cam={:?} char={:?}",
                    res.game_x, res.game_y, res.camera_angle, res.character_angle
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeBigMapSift => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_bigmap_sift,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[大地图 SIFT 测试] pos=({:?}, {:?}) {} elapsed={:.1}ms",
                    res.game_x,
                    res.game_y,
                    res.source_label,
                    res.elapsed_ms.unwrap_or(0.0)
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeOcrScreen => {
            let res = run_cv_probe(
                snapshot,
                capturer,
                pool,
                dbg_seq,
                cv_ocr,
                core,
                CvOcrServices::probe_ocr,
            )
            .await?;
            core.emit_log(
                LogLevel::Info,
                "OCR",
                format!(
                    "[PaddleOCR] {} 耗时 {:.1}ms",
                    res.source_label,
                    res.elapsed_ms.unwrap_or(0.0)
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeWeaponDetails => {
            let res = run_weapon_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[武器详情只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeTalentDetails => {
            let res = run_talent_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[天赋详情只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeCharacterAttributes => {
            let res =
                run_character_attribute_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core)
                    .await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[角色属性只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeRewardResultCards => {
            let res =
                run_reward_result_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[奖励结果页只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeExpeditionStatus => {
            let res = run_expedition_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[派遣页面只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeMining => {
            let res = run_mining_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await?;
            core.emit_log(
                LogLevel::Info,
                "CV",
                format!(
                    "[自动采矿只读识别] {} | {}",
                    res.source_label,
                    res.ocr_text.as_deref().unwrap_or("-")
                ),
            );
            snapshot.cv_debug = res;
            Ok(())
        }
        CoreCommand::ProbeCharacterProfile => {
            let mut details = Vec::new();
            if let Ok(attr) =
                run_character_attribute_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = attr.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("属性: {txt}"));
            }
            if let Ok(wep) =
                run_weapon_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = wep.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("武器: {txt}"));
            }
            if let Ok(tal) =
                run_talent_probe(snapshot, capturer, pool, dbg_seq, cv_ocr, core).await
                && let Some(txt) = tal.ocr_text.filter(|t| !t.trim().is_empty())
            {
                details.push(format!("天赋: {txt}"));
            }
            let summary = if details.is_empty() {
                "当前画面未识别到角色属性/武器/天赋信息（请打开角色界面后重试）".to_string()
            } else {
                details.join(" | ")
            };
            snapshot.last_character_profile = Some(bgi_control::CharacterProfileSnapshot {
                captured_at: format!("{:?}", std::time::SystemTime::now()),
                summary: summary.clone(),
                details,
            });
            core.emit_log(LogLevel::Info, "CharacterDev", summary);
            Ok(())
        }
        other => return Ok(Some(other)),
    };
    res.map(|()| None)
}
