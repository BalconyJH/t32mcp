// SPDX-FileCopyrightText: 2026 Lauterbach GmbH
// SPDX-License-Identifier: Apache-2.0

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Trace32InstanceIdentity {
    pub instance_id: String,
    pub port: u16,
    pub pid: Option<u32>,
    pub started_at: Option<String>,
    pub process_name: Option<String>,
    pub command_line: Option<String>,
    pub software_version: Option<String>,
    pub build: Option<String>,
}

impl Trace32InstanceIdentity {
    pub fn from_observations(
        port: u16,
        pid: Option<u32>,
        software_version: Option<String>,
        build: Option<String>,
    ) -> Self {
        let instance_id = match pid {
            Some(pid) => format!("port-{port}-pid-{pid}"),
            None => format!(
                "port-{port}-{}-{}",
                software_version.as_deref().unwrap_or("unknown"),
                build.as_deref().unwrap_or("unknown")
            ),
        };
        Self {
            instance_id,
            port,
            pid,
            started_at: None,
            process_name: None,
            command_line: None,
            software_version,
            build,
        }
    }

    pub fn restart_hint(previous: &Self, current: &Self) -> Option<String> {
        if previous.port == current.port && previous.instance_id != current.instance_id {
            Some(
                "PowerView instance restarted; symbols/config may be stale; re-run init/symbol load."
                    .to_string(),
            )
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pid_change_marks_same_port_as_restarted() {
        let first = Trace32InstanceIdentity::from_observations(
            20000,
            Some(10),
            Some("R".into()),
            Some("1".into()),
        );
        let second = Trace32InstanceIdentity::from_observations(
            20000,
            Some(11),
            Some("R".into()),
            Some("1".into()),
        );
        assert!(Trace32InstanceIdentity::restart_hint(&first, &second).is_some());
    }

    #[test]
    fn different_port_is_not_a_restart_of_the_same_instance() {
        let first = Trace32InstanceIdentity::from_observations(20000, None, None, None);
        let second = Trace32InstanceIdentity::from_observations(20001, None, None, None);
        assert!(Trace32InstanceIdentity::restart_hint(&first, &second).is_none());
    }
}
