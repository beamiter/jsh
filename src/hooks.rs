/// Hook system: precmd, preexec, chpwd hooks.
use crate::environment::ShellState;

pub fn run_hooks(hook_list: &[String], state: &mut ShellState) {
    for hook in hook_list {
        if let Some(body) = state.functions.resolve(hook) {
            crate::executor::execute_compound(&body, state);
        } else if let Ok(cmds) = crate::parser::parse_shared(hook) {
            for cmd in cmds.iter() {
                crate::executor::execute_complete_command(cmd, state);
            }
        }
    }
}
