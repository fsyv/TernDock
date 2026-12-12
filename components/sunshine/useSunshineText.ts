import { useI18n } from "../../application/i18n/I18nProvider";

const chinese = (zh: string, _en: string) => zh;
const english = (_zh: string, en: string) => en;

export function useSunshineText() {
  const { resolvedLocale } = useI18n();
  return resolvedLocale?.startsWith("zh") ? chinese : english;
}
