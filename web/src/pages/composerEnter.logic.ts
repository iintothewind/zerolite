/**
 * What Enter does in the chat message box, on every device: Enter inserts a
 * newline and Ctrl+Enter (Cmd+Enter on a Mac keyboard) sends. Typing a
 * multi-line message, on a phone keyboard as on a desktop, no longer sends it
 * after the first line. Enter that confirms an IME composition is left to the
 * IME.
 *
 * `send`: the caller prevents the default and sends. `default`: the caller
 * does nothing and the textarea handles the key (a newline for Enter).
 */
export type ComposerEnterAction = 'send' | 'default';

export interface ComposerEnterKey {
  key: string;
  ctrlKey: boolean;
  metaKey: boolean;
  /** An IME composition is in progress. */
  composing: boolean;
}

export function composerEnterAction(event: ComposerEnterKey): ComposerEnterAction {
  if (event.key !== 'Enter' || event.composing) return 'default';
  return event.ctrlKey || event.metaKey ? 'send' : 'default';
}
