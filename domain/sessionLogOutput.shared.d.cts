export interface ProgrammaticLogRewrite {
  sentCommand: string;
  displayCommand: string;
}

export function formatLogTimestamp(timestamp?: number): string;
export function createSessionLogOutputFilter(): {
  append(data: string): string;
  finish(): string;
  registerSudoAutofillInput(input: string): void;
  registerProgrammaticCommandLogRewrite(rewrite?: ProgrammaticLogRewrite): void;
  readonly pendingLength: number;
};
