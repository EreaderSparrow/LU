use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum CheckSeverity {
    Ok,
    Warn,
    Fail,
}

impl CheckSeverity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warn => "WARN",
            Self::Fail => "FAIL",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CheckCategory {
    Runtime,
    Permissions,
    Hardware,
    Audio,
    Camera,
    Dependencies,
}

impl CheckCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Runtime => "Runtime",
            Self::Permissions => "Permissions",
            Self::Hardware => "Hardware",
            Self::Audio => "Audio",
            Self::Camera => "Camera",
            Self::Dependencies => "Dependencies",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub id: String,
    pub category: CheckCategory,
    pub severity: CheckSeverity,
    pub title: String,
    pub detail: String,
    pub remediation: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DoctorReport {
    pub overall: CheckSeverity,
    pub checks: Vec<DoctorCheck>,
    pub ok_count: usize,
    pub warn_count: usize,
    pub fail_count: usize,
}

impl DoctorReport {
    pub fn from_checks(checks: Vec<DoctorCheck>) -> Self {
        let mut ok_count = 0;
        let mut warn_count = 0;
        let mut fail_count = 0;
        let mut overall = CheckSeverity::Ok;

        for check in &checks {
            match check.severity {
                CheckSeverity::Ok => ok_count += 1,
                CheckSeverity::Warn => {
                    warn_count += 1;
                    if overall < CheckSeverity::Warn {
                        overall = CheckSeverity::Warn;
                    }
                }
                CheckSeverity::Fail => {
                    fail_count += 1;
                    overall = CheckSeverity::Fail;
                }
            }
        }

        Self {
            overall,
            checks,
            ok_count,
            warn_count,
            fail_count,
        }
    }
}
