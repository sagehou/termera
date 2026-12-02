# SPDX-License-Identifier: GPL-3.0-only

# The settings page selects the language for application controls and messages.
settings-title = Settings
language-label = Language
language-system-default = System default
language-english = English
language-simplified-chinese = 简体中文

# The profile name is user-provided. Preserve it as supplied in every language.
connection-open = Connect to { $profile }
connection-count =
    { $count ->
        [one] { $number } connection
       *[other] { $number } connections
    }
# A calendar date that the application already formatted for the current language.
recent-activity = Last activity { $date }
locale-save-error = Language preference could not be saved.
