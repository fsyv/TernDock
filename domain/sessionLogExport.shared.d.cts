export function toLocalISOString(date?: Date): string;
export function terminalDataToHtml(terminalData: string, hostLabel: string, timestamp: number): string;
export function terminalPlainTextToHtml(plainText: string, hostLabel: string, timestamp: number): string;
export function wrapTerminalHtmlContent(htmlContent: string, hostLabel: string, timestamp: number): string;
export function safePathSegment(value: string, fallback?: string): string;
