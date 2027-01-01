import type { UserInputQuestion } from "@coop-code/contracts";

export interface PendingUserInputOptionLike {
  readonly label: string;
  readonly description?: string | undefined;
  readonly value?: string | undefined;
  readonly preview?: string | undefined;
  readonly isOther?: boolean | undefined;
}

export interface PendingUserInputVisibleQuestionLike {
  readonly options: ReadonlyArray<PendingUserInputOptionLike>;
  readonly allowCustomAnswer?: boolean | undefined;
}

function normalizePlaceholderText(text: string): string {
  return text
    .normalize("NFKC")
    .trim()
    .toLowerCase()
    .replace(/[—–―−]/g, "-")
    .replace(/\s+/g, " ")
    .replace(/(?:\.\.\.|[.。:：!！?？])+$/u, "")
    .trim();
}

const BARE_PLACEHOLDER_LABELS = new Set([
  "annat",
  "övrigt",
  "other",
  "others",
  "other option",
  "something else",
  "custom",
  "custom option",
  "其他",
  "其它",
  "其他选项",
  "其他選項",
  "自定义",
  "自訂",
  "その他",
  "カスタム",
  "기타",
  "사용자 지정",
  "autre",
  "autres",
  "personnalise",
  "personnalisé",
  "otro",
  "otra",
  "otros",
  "personalizado",
  "sonstiges",
  "andere",
  "anderes",
  "benutzerdefiniert",
  "outro",
  "outra",
  "altro",
  "другое",
  "иное",
]);

const EXPLICIT_PREFIX_PATTERN =
  /^(?:annat|övrigt|other(?:\s+option)?|others|something\s+else|none\s+of\s+the\s+above|custom(?:\s+option)?|其他(?:选项|選項|方式|方案)?|其它(?:选项|選項|方式|方案)?|自定义|自訂|その他|기타|autres?|otros?|otra|sonstiges|andere[sn]?|outr[oa]|altro|другое|иное)$/u;

const EXPLICIT_SUFFIX_CUE_PATTERNS: ReadonlyArray<RegExp> = [
  /^(?:ange|specificera|ange själv|skriv själv|skriv (?:ett )?eget svar)$/u,
  /^(?:please\s+)?(?:specify|explain|describe|elaborate|clarify|type|write|enter|input|provide|state|fill\s+in|custom|free[\s-]?text)(?:\s+(?:your(?:\s+own)?|a\s+custom|custom|own|another|other|below|here|in\s+your\s+own\s+words))?(?:\s+(?:below|here|details?|answer|response|option|choice|text|input|value|reason|preference|approach|one))?$/u,
  /^(?:(?:type|write|enter|input|provide|specify)\s+)?(?:your\s+own|a\s+custom|custom)(?:\s+(?:answer|response|option|choice|text|input|value))?$/u,
  /^in\s+your\s+own\s+words$/u,
  /^(?:请|請)?(?:自己|自行|手动|手動|手工|自由|直接|自定义|自訂|另行)?(?:输入|輸入|填写|填寫|说明|說明|补充|補充|描述|指定|作答|回答|写|寫)(?:你的|自己的|自定义|自訂|其他)?(?:回答|答案|内容|內容|选项|選項|想法|方案|细节|細節)?$/u,
  /^(?:自定义|自訂)(?:输入|輸入|回答|答案|选项|選項|内容|內容|回复|回覆)?$/u,
  /^(?:在?下方(?:输入|輸入|填写|填寫)|自己填|自行填)$/u,
  /^(?:自由|自分で|直接|具体的に|詳細を?)?(?:入力|記入|記述|指定|回答)(?:してください)?$/u,
  /^(?:カスタム|指定してください|記入してください|入力してください|具体的に教えてください)$/u,
  /^(?:직접|자유|구체적으로|사용자)?\s*(?:입력|작성|지정|서술|답변)(?:해\s*주세요|하기)?$/u,
  /^(?:veuillez\s+|merci\s+de\s+|[àa]\s+)?(?:pr[ée]ciser|pr[ée]cisez|sp[ée]cifier|saisir|indiquer|d[ée]crire|personnalis[ée]|votre\s+propre(?:\s+r[ée]ponse)?)$/u,
  /^(?:por\s+favor[,\s]*)?(?:especificar|especifique|especifica|indicar|indique|escribir|describir|digitar|informar|personalizado|tu\s+propia(?:\s+respuesta)?|sua\s+pr[óo]pria(?:\s+resposta)?)$/u,
  /^(?:bitte\s+)?(?:angeben|spezifizieren|erl[äa]utern|beschreiben|eingeben|benutzerdefiniert|eigene(?:\s+antwort)?)$/u,
  /^(?:per\s+favore[,\s]*)?(?:specificare|specifica|inserire|descrivere|indicare|personalizzato|tua\s+risposta)$/u,
  /^(?:пожалуйста[,\s]*)?(?:укажите|указать|опишите|описать|введите|ввести|свой\s+вариант|свой\s+ответ|вручную)$/u,
];

const DIRECT_CUSTOM_LABEL_PATTERNS: ReadonlyArray<RegExp> = [
  /^skriv (?:ett )?eget svar$/u,
  /^(?:type|write|enter|input|provide|specify)\s+(?:your\s+own|a\s+custom|custom|something\s+else)(?:\s+(?:answer|response|option|choice|reply|text|input|value))?$/u,
  /^(?:custom\s+(?:answer|response|input|reply|text)|free[\s-]?text|free\s*form)$/u,
  /^(?:自己|自行|手动|手動|手工|自由|直接)(?:输入|輸入|填写|填寫|作答|回答)$/u,
  /^(?:自定义|自訂)(?:输入|輸入|回答|答案|选项|選項|内容|內容|回复|回覆)$/u,
  /^(?:输入|輸入|填写|填寫)(?:你的|自己的|自定义|自訂|其他)?(?:回答|答案|内容|內容|选项|選項)$/u,
  /^(?:自由|自分で|直接|カスタム)(?:入力|記入|回答|記述)$/u,
  /^(?:独自|カスタム)の?(?:回答|入力|オプション)(?:を入力)?$/u,
  /^(?:직접|자유)\s*(?:입력|작성|답변)$/u,
  /^사용자\s*지정\s*(?:입력|답변|옵션)$/u,
  /^(?:saisir\s+votre\s+propre\s+r[ée]ponse|r[ée]ponse\s+personnalis[ée]e)$/u,
  /^(?:escribir\s+tu\s+propia\s+respuesta|respuesta\s+personalizada)$/u,
  /^(?:eigene\s+antwort(?:\s+eingeben)?|digite\s+sua\s+pr[óo]pria\s+resposta|resposta\s+personalizada)$/u,
  /^(?:scrivi\s+la\s+tua\s+risposta|risposta\s+personalizzata|свой\s+вариант|свой\s+ответ|ввести\s+свой\s+ответ)$/u,
];

const PLACEHOLDER_DESCRIPTION_PATTERN =
  /(?:specify|type\s+your\s+own|write\s+your\s+own|enter\s+(?:your\s+own|a?\s*custom|another|other)|provide\s+(?:your\s+own|another|a?\s*custom|other)|describe\s+(?:your|another|other)|explain\s+(?:your|another|other)|custom\s+(?:answer|response|option|input|value|text)|free[\s-]?text|in\s+your\s+own\s+words|something\s+else|自己输入|自行输入|手动输入|手工输入|自由输入|请说明|請說明|请补充|請補充|自定义|自訂|输入(?:你的|自己的|其他|自定义)|輸入(?:你的|自己的|其他|自訂)|填写|填寫|自由入力|自分で入力|具体的に|指定してください|직접\s*입력|구체적으로|pr[ée]cis(?:er|ez)|sp[ée]cifier|especific(?:ar|que)|angeben|spezifizieren|digitar|укажите|свой\s+(?:вариант|ответ))/u;

function matchesExplicitSuffixCue(cue: string): boolean {
  const normalizedCue = normalizePlaceholderText(cue);
  return (
    normalizedCue.length === 0 ||
    EXPLICIT_SUFFIX_CUE_PATTERNS.some((pattern) => pattern.test(normalizedCue))
  );
}

function splitExplicitPlaceholderLabel(
  normalizedLabel: string,
): { readonly prefix: string; readonly cue: string } | null {
  const parenMatch = /^(.*?)\s*\(([^()]+)\)$/u.exec(normalizedLabel);
  if (parenMatch) {
    return { prefix: parenMatch[1]!.trim(), cue: parenMatch[2]!.trim() };
  }
  const sepMatch = /^(.*?)\s*(?:-|:|,|\/)\s*(.+)$/u.exec(normalizedLabel);
  if (sepMatch) {
    return { prefix: sepMatch[1]!.trim(), cue: sepMatch[2]!.trim() };
  }
  return null;
}

export function isRedundantCustomAnswerOption(option: PendingUserInputOptionLike): boolean {
  if (option.preview && option.preview.trim().length > 0) {
    return false;
  }
  if (option.isOther === true) return true;
  const normalizedLabel = normalizePlaceholderText(option.label);
  if (normalizedLabel.length === 0) {
    return false;
  }
  if (DIRECT_CUSTOM_LABEL_PATTERNS.some((pattern) => pattern.test(normalizedLabel))) {
    return true;
  }
  const split = splitExplicitPlaceholderLabel(normalizedLabel);
  if (split && EXPLICIT_PREFIX_PATTERN.test(split.prefix) && matchesExplicitSuffixCue(split.cue)) {
    return true;
  }
  if (!BARE_PLACEHOLDER_LABELS.has(normalizedLabel)) {
    return false;
  }
  const normalizedDescription = option.description
    ? normalizePlaceholderText(option.description)
    : "";
  if (normalizedDescription.length === 0 || normalizedDescription === normalizedLabel) {
    return true;
  }
  return (
    BARE_PLACEHOLDER_LABELS.has(normalizedDescription) ||
    /^(?:another|other|custom|different)\s+(?:option|choice|value|answer|response)$/u.test(
      normalizedDescription,
    ) ||
    /(?:\b(?:enter|type|write)\b.*\b(?:answer|response|choice|input|text)\b|其他答案|其它答案|其他选项|其它选项|以上都不是)/u.test(
      normalizedDescription,
    ) ||
    PLACEHOLDER_DESCRIPTION_PATTERN.test(normalizedDescription) ||
    matchesExplicitSuffixCue(normalizedDescription)
  );
}

export function visiblePendingUserInputOptions<
  Q extends PendingUserInputVisibleQuestionLike = UserInputQuestion,
>(
  question: Q | null | undefined,
  selectedOptionValues: ReadonlyArray<string> = [],
  options?: { readonly canTypeCustomAnswer?: boolean },
): ReadonlyArray<Q["options"][number]> {
  if (!question) {
    return [];
  }
  const canFold = question.allowCustomAnswer !== false && (options?.canTypeCustomAnswer ?? true);
  if (!canFold) {
    return question.options;
  }
  let visible: Q["options"][number][] | undefined;
  for (let index = 0; index < question.options.length; index++) {
    const option = question.options[index]!;
    if (
      isRedundantCustomAnswerOption(option) &&
      (option.isOther === true ||
        (!selectedOptionValues.includes(option.value ?? option.label.trim()) &&
          !(option.value === undefined && selectedOptionValues.includes(option.label))))
    ) {
      visible ??= question.options.slice(0, index);
      continue;
    }
    visible?.push(option);
  }
  return visible ?? question.options;
}
