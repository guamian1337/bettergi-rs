mod cv_ops;
mod file_ops;
mod genshin_and_region;
mod input_and_game;
mod overlay_io;

#[allow(unused_imports)]
use super::*;

impl CoreHostKernel {
    pub(super) fn sync_call_impl(
        &self,
        method: &str,
        args: Vec<HostValue>,
    ) -> Result<HostValue, HostError> {
        let name = canonical_method(method);
        if self.cancel.load(Ordering::Acquire)
            && !matches!(
                name.as_str(),
                "log.info"
                    | "log.warn"
                    | "log.error"
                    | "log.debug"
                    | "htmlMask.close"
                    | "htmlMask.closeAll"
                    | "dispatcher.clearAllTriggers"
                    | "cts.cancel"
                    | "cts.dispose"
            )
        {
            return Err(HostError::Cancelled);
        }
        if let Some(routed) = self.router.dispatch_sync(&name, args.clone()) {
            return routed;
        }
        let key = name.as_str();
        if matches!(
            key,
            "log.info"
                | "log.warn"
                | "log.error"
                | "log.debug"
                | "notification.send"
                | "notification.error"
                | "serverTime.getServerTimeZoneOffset"
        ) || key.starts_with("mask.")
            || key.starts_with("htmlMask.")
        {
            return self.dispatch_overlay_io(method, key, &args);
        }
        if key.starts_with("file.") {
            return self.dispatch_file_ops(method, key, &args);
        }
        if matches!(
            key,
            "captureGameRegion" | "imageRegion.new" | "recognitionObject.templateMatch"
        ) || key.starts_with("mat.")
            || key.starts_with("cv2.")
        {
            return self.dispatch_cv_ops(method, key, &args);
        }
        if key.starts_with("genshin.")
            || key.starts_with("dispatcher.")
            || key.starts_with("region.")
        {
            return self.dispatch_genshin_and_region(method, key, &args);
        }
        self.dispatch_input_and_game(method, key, &args)
    }
}
