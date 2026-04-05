use notify_rust::Notification;
use std::time::Duration;

pub struct NotificationManager;

impl NotificationManager {
    pub fn new() -> Self {
        Self
    }

    pub fn show_session_summary(
        &self,
        duration: Duration,
        command_count: usize,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let hours = duration.as_secs() / 3600;
        let minutes = (duration.as_secs() % 3600) / 60;

        Notification::new()
            .summary("📊 Recap Session Summary")
            .body(&format!(
                "{} commands executed in {}h{:02}m",
                command_count, hours, minutes
            ))
            .timeout(5000)
            .show()?;

        Ok(())
    }

    pub fn show_productivity_alert(&self, message: &str) -> Result<(), Box<dyn std::error::Error>> {
        Notification::new()
            .summary("⚡ Recap Productivity Alert")
            .body(message)
            .timeout(3000)
            .show()?;

        Ok(())
    }

    pub fn show_error_notification(
        &self,
        error_count: usize,
        most_common_error: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if error_count > 0 {
            Notification::new()
                .summary("❌ Recap Error Report")
                .body(&format!(
                    "{} errors detected. Most common: {}",
                    error_count, most_common_error
                ))
                .timeout(4000)
                .show()?;
        }

        Ok(())
    }

    pub fn show_goal_achieved(&self, goal: &str) -> Result<(), Box<dyn std::error::Error>> {
        Notification::new()
            .summary("🎯 Recap Goal Achieved!")
            .body(goal)
            .timeout(5000)
            .show()?;

        Ok(())
    }
}

pub fn should_notify_long_session(current_duration: Duration) -> bool {
    current_duration > Duration::from_secs(4 * 3600) // 4 hours
}

pub fn should_notify_high_error_rate(error_count: usize, total_commands: usize) -> bool {
    total_commands > 10 && error_count as f32 / total_commands as f32 > 0.3 // 30% error rate
}
