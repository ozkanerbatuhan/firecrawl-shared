//! Keeps the browser from outliving this process.

/// Put this process in a job that Windows ends together with it, so a crash
/// or a kill also takes the headless browser down.
#[cfg(windows)]
pub fn end_with_this_process() -> Result<(), String> {
  use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
  };
  use windows_sys::Win32::System::Threading::GetCurrentProcess;

  let failed = |what: &str| format!("could not {what}: {}", std::io::Error::last_os_error());
  // SAFETY: plain calls with valid arguments. The job handle is kept open on
  // purpose: Windows closes it when this process ends, which ends the job.
  unsafe {
    let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
    if job.is_null() {
      return Err(failed("create a job"));
    }
    let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    let size = std::mem::size_of_val(&limits) as u32;
    if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) == 0 {
      return Err(failed("limit the job"));
    }
    if AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
      return Err(failed("join the job"));
    }
  }
  Ok(())
}

#[cfg(not(windows))]
pub fn end_with_this_process() -> Result<(), String> {
  Ok(())
}
