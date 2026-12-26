// Command-boundary validation and privacy-preserving logging (design D10).
//
// Agent chat commands validate user input before touching a runtime or the
// database, and diagnostics carry only identifying fields and an error
// category — never message bodies.

use std::path::Path;

use crate::listen::claude_bar::MAX_MESSAGE_UNITS;

/// Longest accepted conversation title, in characters.
const MAX_TITLE_CHARS: usize = 120;

/// Rejection categories for agent chat input; messages never echo the input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    /// The prompt is empty or whitespace only.
    EmptyPrompt,
    /// The prompt exceeds the UTF-16 unit budget.
    PromptTooLong,
    /// The working directory does not exist.
    CwdMissing,
    /// The working directory path is not a directory.
    CwdNotDirectory,
    /// The conversation title is empty once trimmed.
    EmptyTitle,
    /// The conversation title exceeds the character budget.
    TitleTooLong,
}

impl std::fmt::Display for InputError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::EmptyPrompt => "message is empty",
            Self::PromptTooLong => "message is too long",
            Self::CwdMissing => "working directory does not exist",
            Self::CwdNotDirectory => "working directory is not a directory",
            Self::EmptyTitle => "title is empty",
            Self::TitleTooLong => "title is too long",
        })
    }
}

impl std::error::Error for InputError {}

/// Validate a user prompt: non-empty once trimmed and within the same UTF-16
/// unit budget the existing command bar enforces.
pub fn validate_prompt(prompt: &str) -> Result<(), InputError> {
    if prompt.trim().is_empty() {
        return Err(InputError::EmptyPrompt);
    }
    if prompt.encode_utf16().count() > MAX_MESSAGE_UNITS {
        return Err(InputError::PromptTooLong);
    }
    Ok(())
}

/// Validate and trim a conversation title.
pub fn validate_title(title: &str) -> Result<String, InputError> {
    let trimmed = title.trim();
    if trimmed.is_empty() {
        return Err(InputError::EmptyTitle);
    }
    if trimmed.chars().count() > MAX_TITLE_CHARS {
        return Err(InputError::TitleTooLong);
    }
    Ok(trimmed.to_string())
}

/// Validate that the conversation working directory exists and is a
/// directory.
pub fn validate_cwd(cwd: &Path) -> Result<(), InputError> {
    if !cwd.exists() {
        return Err(InputError::CwdMissing);
    }
    if !cwd.is_dir() {
        return Err(InputError::CwdNotDirectory);
    }
    Ok(())
}

/// Log an agent chat failure with only identifying fields and a category.
/// Message bodies and raw protocol payloads are never passed here (design
/// D10).
pub fn log_agent_error(session_id: &str, agent: &str, protocol: &str, category: &str) {
    log::warn!(
        "agent chat error: session={session_id} agent={agent} protocol={protocol} category={category}"
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_prompt_is_rejected() {
        assert_eq!(validate_prompt(""), Err(InputError::EmptyPrompt));
        assert_eq!(validate_prompt("   \n\t"), Err(InputError::EmptyPrompt));
        assert!(validate_prompt("hello").is_ok());
    }

    #[test]
    fn oversized_prompt_is_rejected_in_utf16_units() {
        let at_limit = "a".repeat(MAX_MESSAGE_UNITS);
        assert!(validate_prompt(&at_limit).is_ok());

        let over_limit = "a".repeat(MAX_MESSAGE_UNITS + 1);
        assert_eq!(validate_prompt(&over_limit), Err(InputError::PromptTooLong));

        // A surrogate pair counts as two UTF-16 units, so this prompt is over
        // the budget even though it has fewer Unicode scalar values.
        let emoji = "\u{1f600}".repeat(MAX_MESSAGE_UNITS / 2 + 1);
        assert_eq!(validate_prompt(&emoji), Err(InputError::PromptTooLong));
    }

    #[test]
    fn titles_are_trimmed_and_bounded() {
        assert_eq!(validate_title("  Plan sprint  ").unwrap(), "Plan sprint");
        assert_eq!(validate_title("   "), Err(InputError::EmptyTitle));
        assert!(validate_title(&"a".repeat(MAX_TITLE_CHARS)).is_ok());
        assert_eq!(
            validate_title(&"a".repeat(MAX_TITLE_CHARS + 1)),
            Err(InputError::TitleTooLong)
        );
    }

    #[test]
    fn missing_or_non_directory_cwd_is_rejected() {
        let dir = tempfile::tempdir().unwrap();
        assert!(validate_cwd(dir.path()).is_ok());

        let missing = dir.path().join("does-not-exist");
        assert_eq!(validate_cwd(&missing), Err(InputError::CwdMissing));

        let file = dir.path().join("notes.txt");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(validate_cwd(&file), Err(InputError::CwdNotDirectory));
    }
}
