use std::fmt;
use std::future::IntoFuture;
use std::io::{self, Write};
use std::sync::Arc;

use cliclack::{StringCursor, Theme, ThemeState};
use console::{Key, Term};
use futures_util::future::BoxFuture;

use super::menu::{Menu, menu_height};
use super::{Answer, ExpectedKind, Input, PromptError, PromptState, Validation};
use crate::console::Console;
use crate::console::theme::ConsoleTheme;
use crate::error::{Error, Result};

type Options<T> = Arc<dyn Fn(String) -> BoxFuture<'static, Result<Vec<super::Choice<T>>>> + Send + Sync>;

/// A menu whose options come from a search that runs as the user types, from
/// [`Console::search`](super::Console::search).
///
/// Set its options, then await it for the picked value or a [`PromptError`](super::PromptError).
///
/// Typing changes the search, the Up and Down keys move through the results, and Enter picks the
/// highlighted one. Tests answer it with `expects_search`, which runs the search and picks a
/// value from its results.
#[must_use = "a prompt does nothing unless awaited"]
pub struct SearchPrompt<'a, T> {
    state: PromptState<'a, T>,
    input: Search<T>,
}

impl<T> fmt::Debug for SearchPrompt<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.state.fmt_debug(f, "SearchPrompt", ExpectedKind::Search)
    }
}

impl<'a, T: Clone + Eq + Send + 'static> SearchPrompt<'a, T> {
    pub(super) fn new<F, Fut, I, S>(console: &'a mut Console, question: String, options: F) -> Self
    where
        F: Fn(String) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<I>> + Send + 'static,
        I: IntoIterator<Item = S>,
        S: Into<super::Choice<T>>,
    {
        let options = Arc::new(move |query| {
            let options = options(query);
            Box::pin(async move { Ok(options.await?.into_iter().map(Into::into).collect()) }) as BoxFuture<'static, _>
        });

        Self {
            state: PromptState::new(console, question),
            input: Search {
                options,
                placeholder: None,
            },
        }
    }

    /// Show a hint in the search input while it's empty.
    #[must_use = "use the returned builder"]
    pub fn placeholder(mut self, placeholder: impl Into<String>) -> Self {
        self.input.placeholder = Some(placeholder.into());
        self
    }
}

impl<'a, T: Clone + Eq + Send + 'static> IntoFuture for SearchPrompt<'a, T> {
    type Output = std::result::Result<T, PromptError>;
    type IntoFuture = BoxFuture<'a, Self::Output>;

    fn into_future(self) -> Self::IntoFuture {
        self.state.run(self.input)
    }
}

struct Search<T> {
    options: Options<T>,
    placeholder: Option<String>,
}

fn failed(question: &str, error: Error) -> PromptError {
    PromptError::Search {
        question: question.to_owned(),
        source: error.into(),
    }
}

impl<T: Clone + Eq + Send + 'static> Input<T> for Search<T> {
    fn kind(&self) -> ExpectedKind {
        ExpectedKind::Search
    }

    fn decode(&self, _question: &str, _answer: Answer) -> std::result::Result<T, PromptError> {
        unreachable!("a search resolves its scripted answer after running the search")
    }

    fn resolve(&self, question: &str, answer: Answer) -> BoxFuture<'static, std::result::Result<T, PromptError>> {
        let Answer::Search { query, answer } = answer else {
            unreachable!("the prompt checks answer types")
        };
        let options = Arc::clone(&self.options);
        let question = question.to_owned();

        Box::pin(async move {
            let results = options(query.clone()).await.map_err(|error| failed(&question, error))?;
            Menu::new(results)
                .decode(&question, &answer)
                .map_err(|error| match error {
                    PromptError::InvalidChoice { question, reason } => PromptError::InvalidChoice {
                        question,
                        reason: format!("{reason} in the results for {query:?}"),
                    },
                    error => error,
                })
        })
    }

    fn interact(
        &self,
        question: &str,
        _default: Option<&T>,
        _validation: &Validation<T>,
    ) -> std::result::Result<T, PromptError> {
        let runtime = tokio::runtime::Handle::current();
        let search = |query: String| {
            runtime
                .block_on((self.options)(query))
                .map_err(|error| failed(question, error))
        };
        let mut placeholder = StringCursor::default();
        placeholder.extend(self.placeholder.as_deref().unwrap_or_default());

        let mut term = Term::stderr();
        let mut list = List {
            input: StringCursor::default(),
            results: search(String::new())?,
            selected: 0,
            start: 0,
            height: menu_height(),
        };
        let mut state = ThemeState::Active;
        let mut previous = String::new();
        term.hide_cursor()?;

        loop {
            let frame = list.render(question, &state, &placeholder);
            redraw(&mut term, &previous, &frame)?;
            previous = frame;

            match state {
                ThemeState::Submit => return Ok(list.results[list.selected].value.clone()),
                ThemeState::Cancel => return Err(PromptError::Cancelled),
                _ => state = ThemeState::Active,
            }

            match term.read_key_raw() {
                Ok(Key::Escape | Key::CtrlC) => state = ThemeState::Cancel,
                Ok(Key::Enter) if list.results.is_empty() => state = ThemeState::Error("No results.".to_owned()),
                Ok(Key::Enter) => state = ThemeState::Submit,
                Ok(Key::ArrowUp) => list.select(list.selected.saturating_sub(1)),
                Ok(Key::ArrowDown) => list.select(list.selected + 1),
                Ok(key) => {
                    if list.edit(&key) {
                        list.results = match search(list.input.to_string()) {
                            Ok(results) => results,
                            Err(error) => {
                                // End the prompt's frame so it doesn't look like it still waits for input.
                                redraw(
                                    &mut term,
                                    &previous,
                                    &list.render(question, &ThemeState::Cancel, &placeholder),
                                )?;
                                return Err(error);
                            }
                        };
                        list.select(0);
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => state = ThemeState::Cancel,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

/// The search input and the visible part of its results.
struct List<T> {
    input: StringCursor,
    results: Vec<super::Choice<T>>,
    selected: usize,
    start: usize,
    height: usize,
}

impl<T> List<T> {
    /// Highlight a result and scroll it into view.
    fn select(&mut self, index: usize) {
        self.selected = index.min(self.results.len().saturating_sub(1));
        self.start = self
            .start
            .min(self.selected)
            .max((self.selected + 1).saturating_sub(self.height));
    }

    /// Apply an editing key to the input, and return whether the search changed.
    fn edit(&mut self, key: &Key) -> bool {
        let before = self.input.to_string();
        match key {
            Key::Char(character) if !character.is_control() => self.input.insert(*character),
            Key::Backspace => self.input.delete_left(),
            Key::Del => self.input.delete_right(),
            Key::ArrowLeft => self.input.move_left(),
            Key::ArrowRight => self.input.move_right(),
            Key::Home => self.input.move_home(),
            Key::End => self.input.move_end(),
            _ => {}
        }
        self.input.to_string() != before
    }

    fn render(&self, question: &str, state: &ThemeState, placeholder: &StringCursor) -> String {
        let theme = ConsoleTheme;
        let finished = matches!(state, ThemeState::Submit | ThemeState::Cancel);

        let mut frame = theme.format_header(state, question);
        if !finished {
            frame += &if self.input.is_empty() {
                theme.format_placeholder(state, placeholder)
            } else {
                theme.format_input(state, &self.input)
            };
        }
        for (index, result) in self.results.iter().enumerate().skip(self.start).take(self.height) {
            frame += &theme.format_select_item(state, index == self.selected, &result.label, &result.hint);
        }
        let message = if self.results.is_empty() {
            "No results.".to_owned()
        } else {
            let has_below = self.start + self.height < self.results.len();
            theme.format_scroll_indicator(state, self.start > 0, has_below)
        };
        frame + &theme.format_footer_with_message(state, &message)
    }
}

/// Replace the previous frame with the next one, counting the rows that long lines wrap onto.
fn redraw(term: &mut Term, previous: &str, frame: &str) -> io::Result<()> {
    if previous == frame {
        return Ok(());
    }
    let width = usize::from(term.size().1).max(1);
    let rows = previous
        .lines()
        .map(|line| console::measure_text_width(line).max(1).div_ceil(width))
        .sum();
    term.clear_last_lines(rows)?;
    term.write_all(frame.as_bytes())?;
    term.flush()
}
