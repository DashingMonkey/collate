declare module 'monaco-editor/editor/browser/coreCommands';
declare module 'monaco-editor/languages/features/json/tokenization' {
  export function createTokenizationSupport(
    supportComments: boolean,
  ): import('monaco-editor/editor/editor.api').languages.TokensProvider;
}
