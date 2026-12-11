import {
  terminalDataToHtml,
  terminalPlainTextToHtml,
  toLocalISOString,
  wrapTerminalHtmlContent,
} from '../domain/sessionLogExport.shared.cjs';
import { createTerminalTextRenderer, terminalDataToPlainText } from '@/domain/terminalLogSanitizer.shared.cjs';
import { createSessionLogOutputFilter, formatLogTimestamp, type ProgrammaticLogRewrite } from '../domain/sessionLogOutput.shared.cjs';
import type { SessionLogFormat } from '../domain/models/history';
import { netcattyBridge } from '../infrastructure/services/netcattyBridge';

type LogContent = {
  terminalData: string;
  hostLabel: string;
  startTime: number;
  plainText?: boolean;
};

type LogFormatter = {
  timestamp(startTime: number): string;
  content(payload: LogContent, format: SessionLogFormat): string;
  createLive: typeof createLiveSessionLog;
};

type LiveLogOptions = {
  format: SessionLogFormat;
  hostLabel: string;
  startTime: number;
  timestampsEnabled?: boolean;
  initialLine?: string;
  alternateScreenActive?: boolean;
};

const FLUSH_INTERVAL = 500;
const FLUSH_SIZE = 64 * 1024;

function createLiveSessionLog(
  options: LiveLogOptions,
  write: (data: string | null, finalize: boolean) => Promise<void>,
) {
  const filter = createSessionLogOutputFilter();
  const renderer = options.format !== 'raw' ? createTerminalTextRenderer({
    alternateScreenActive: options.alternateScreenActive,
  }) : null;
  let raw = '';
  let pendingText: { data: string; timestamp: number }[] = [];
  let buffered = 0;
  let timer: ReturnType<typeof setTimeout> | undefined;
  let retryDelay = FLUSH_INTERVAL;
  let processing = Promise.resolve();
  let finishing: Promise<void> | undefined;
  let historyDirty = false;
  let separateFirstLine = !!options.initialLine && !/[\r\n]$/.test(options.initialLine);
  let pendingReturn = false;

  function buffer(data: string) {
    if (!data) return;
    buffered += data.length;
    if (renderer) {
      pendingText.push({ data, timestamp: Date.now() });
    } else {
      raw += data;
    }
  }

  function schedule(delay = FLUSH_INTERVAL) {
    if (timer !== undefined || finishing) return;
    timer = setTimeout(() => {
      timer = undefined;
      void flush().then(() => {
        retryDelay = FLUSH_INTERVAL;
      }, () => {
        schedule(retryDelay);
        retryDelay = Math.min(retryDelay * 2, 5000);
      });
    }, delay);
  }

  async function save(finalize: boolean, prepare: boolean) {
    if (finalize) {
      if (pendingReturn) buffer(filter.append('\n\r'));
      buffer(filter.finish());
    }
    buffered = 0;
    if (!renderer) {
      const data = raw;
      raw = '';
      try {
        if (data || finalize) await write(data || null, finalize);
      } catch (error) {
        raw = data + raw;
        throw error;
      }
      return;
    }
    for (const chunk of pendingText) {
      renderer.feed(chunk.data, options.timestampsEnabled ? chunk.timestamp : undefined);
    }
    historyDirty ||= pendingText.length > 0;
    pendingText = [];
    if (finalize) renderer.finish();
    if (historyDirty || finalize || prepare) {
      const renderOptions = {
        includePendingClearedScreen: !finalize,
        formatLine: options.timestampsEnabled
          ? (line: string, timestamp?: number) => line ? `[${formatLogTimestamp(timestamp)}] ${line}` : line
          : undefined,
      };
      const data = options.format === 'html'
        ? wrapTerminalHtmlContent(renderer.toHtmlContent(renderOptions), options.hostLabel, options.startTime)
        : renderer.toString(renderOptions);
      await write(data, finalize);
      historyDirty = false;
    }
  }

  function flush(finalize = false, prepare = false) {
    if (finishing) return finishing;
    clearTimeout(timer);
    timer = undefined;
    const persisted = processing.then(() => save(finalize, prepare));
    processing = persisted.catch(() => {});
    if (finalize) finishing = persisted;
    if (!prepare) return persisted;
    return persisted.then(() => finishing, (error) => {
      schedule(retryDelay);
      throw error;
    });
  }

  if (options.initialLine) {
    buffer(filter.append(options.initialLine));
    schedule();
  }
  return {
    append(data: string) {
      if (!data || finishing) return;
      if (pendingReturn) {
        pendingReturn = false;
        data = data.startsWith('\n') ? '\r' + data : '\n\r' + data;
      } else if (separateFirstLine) {
        separateFirstLine = false;
        if (data === '\r') {
          pendingReturn = true;
          return;
        }
        if (data.startsWith('\r') && !data.startsWith('\r\n')) data = '\n' + data;
      }
      buffer(filter.append(data));
      if (buffered + filter.pendingLength >= FLUSH_SIZE && timer !== undefined) {
        clearTimeout(timer);
        timer = undefined;
        schedule(0);
      } else if (buffered > 0) {
        schedule(buffered >= FLUSH_SIZE ? 0 : FLUSH_INTERVAL);
      }
    },
    registerInput(data: string | Uint8Array, rewrite?: ProgrammaticLogRewrite) {
      if (typeof data === 'string') filter.registerSudoAutofillInput(data);
      filter.registerProgrammaticCommandLogRewrite(rewrite);
    },
    flush,
  };
}

export function installRustSessionLogFormatter() {
  const bridge = netcattyBridge.get() as (NetcattyBridge & {
    installSessionLogFormatter?: (formatter: LogFormatter) => void;
  }) | undefined;
  bridge?.installSessionLogFormatter?.({
    timestamp: (startTime) => toLocalISOString(new Date(startTime)),
    content({ terminalData, hostLabel, startTime, plainText }, format) {
      if (format === 'raw') return terminalData;
      if (format === 'html') {
        return plainText
          ? terminalPlainTextToHtml(terminalData, hostLabel, startTime)
          : terminalDataToHtml(terminalData, hostLabel, startTime);
      }
      return plainText ? terminalData : terminalDataToPlainText(terminalData);
    },
    createLive: createLiveSessionLog,
  });
}
