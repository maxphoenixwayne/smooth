//! The logon task belongs to the current user, and runs only in that user's interactive session.
use super::{wrong, Done};
use smooth_platform::util;
use std::path::{Path, PathBuf};
use windows::core::*;
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::TaskScheduler::*;
use windows::Win32::System::Variant::VARIANT;

pub(super) struct Task {
    pub enabled: bool,
    pub path: PathBuf,
}

fn missing(e: &windows::core::Error) -> bool {
    e.code() == HRESULT::from_win32(2)
}

fn name(sid: &str) -> BSTR {
    BSTR::from(format!("Smooth-{sid}").as_str())
}

fn with_scheduler<T>(f: impl FnOnce(&ITaskService, &ITaskFolder, &str, &BSTR) -> windows::core::Result<T>) -> windows::core::Result<T> {
    let sid = util::own_sid().ok_or_else(|| wrong("Cannot find the current user SID"))?;
    // Called both before RoInitialize at startup and on the UI's existing STA.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() };
        }
    }
    let _apartment = Apartment;
    unsafe {
        let service: ITaskService = CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER)?;
        let empty = VARIANT::default();
        service.Connect(&empty, &empty, &empty, &empty)?;
        let root = service.GetFolder(&BSTR::from(r"\"))?;
        f(&service, &root, &sid, &name(&sid))
    }
}

fn read_at(root: &ITaskFolder, name: &BSTR) -> windows::core::Result<Option<Task>> {
    unsafe {
        let task = match root.GetTask(name) {
            Ok(task) => task,
            Err(e) if missing(&e) => return Ok(None),
            Err(e) => return Err(e),
        };
        let action: IExecAction = task.Definition()?.Actions()?.get_Item(1)?.cast()?;
        let mut path = BSTR::default();
        action.Path(&mut path)?;
        Ok(Some(Task { enabled: task.Enabled()?.as_bool(), path: PathBuf::from(path.to_string()) }))
    }
}

pub(super) fn read() -> windows::core::Result<Option<Task>> {
    with_scheduler(|_, root, _, name| read_at(root, name))
}

fn register_at(service: &ITaskService, root: &ITaskFolder, sid: &str, name: &BSTR, path: &Path) -> Done {
    unsafe {
        let def = service.NewTask(0)?;
        def.RegistrationInfo()?.SetDescription(&BSTR::from("Start Smooth when this user signs in"))?;
        let user = BSTR::from(sid);
        let principal = def.Principal()?;
        principal.SetUserId(&user)?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN)?;
        principal.SetRunLevel(TASK_RUNLEVEL_LUA)?;
        let trigger: ILogonTrigger = def.Triggers()?.Create(TASK_TRIGGER_LOGON)?.cast()?;
        trigger.SetUserId(&user)?;
        trigger.SetDelay(&BSTR::from("PT0S"))?;
        let settings = def.Settings()?;
        settings.SetEnabled(VARIANT_TRUE)?;
        settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW)?;
        settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;
        settings.SetRunOnlyIfIdle(VARIANT_FALSE)?;
        settings.SetRunOnlyIfNetworkAvailable(VARIANT_FALSE)?;
        // This is a long-running desktop shell, not a short batch job.
        settings.SetExecutionTimeLimit(&BSTR::from("PT0S"))?;
        let action: IExecAction = def.Actions()?.Create(TASK_ACTION_EXEC)?.cast()?;
        action.SetPath(&BSTR::from(path.to_string_lossy().as_ref()))?;
        action.SetArguments(&BSTR::from("--autostart"))?;
        if let Some(dir) = path.parent() {
            action.SetWorkingDirectory(&BSTR::from(dir.to_string_lossy().as_ref()))?;
        }
        let empty = VARIANT::default();
        root.RegisterTaskDefinition(name, &def, TASK_CREATE_OR_UPDATE.0, &VARIANT::from(sid), &empty, TASK_LOGON_INTERACTIVE_TOKEN, &empty)?;
        Ok(())
    }
}

pub(super) fn register(path: &Path) -> Done {
    with_scheduler(|service, root, sid, name| register_at(service, root, sid, name, path))
}

fn delete_at(root: &ITaskFolder, name: &BSTR) -> Done {
    match unsafe { root.DeleteTask(name, 0) } {
        Err(e) if missing(&e) => Ok(()),
        result => result,
    }
}

pub(super) fn delete() -> Done {
    with_scheduler(|_, root, _, name| delete_at(root, name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_per_user() {
        assert_eq!(name("S-1-5-21-123").to_string(), "Smooth-S-1-5-21-123");
        assert_ne!(name("S-1-5-21-123"), name("S-1-5-21-456"));
    }

    // Requires the Windows Task Scheduler service. Never touches the real autostart task.
    #[test]
    #[ignore]
    fn register_and_remove() -> Done {
        with_scheduler(|service, root, sid, _| {
            let name = BSTR::from(format!("Smooth-test-{sid}-{}", std::process::id()).as_str());
            let path = std::env::current_exe().map_err(wrong)?;
            let result = (|| {
                register_at(service, root, sid, &name, &path)?;
                let task = read_at(root, &name)?.ok_or_else(|| wrong("Test task missing"))?;
                if !task.enabled || task.path != path {
                    return Err(wrong("Test task state did not match"));
                }
                Ok(())
            })();
            let cleanup = delete_at(root, &name);
            result.and(cleanup)?;
            if read_at(root, &name)?.is_some() {
                return Err(wrong("Test task not removed"));
            }
            Ok(())
        })
    }
}
