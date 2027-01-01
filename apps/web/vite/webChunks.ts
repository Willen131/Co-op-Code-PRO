interface WebChunkSplitGroup {
  name: string;
  test: RegExp;
  priority: number;
  entriesAware?: boolean;
}

const NODE_MODULES_PREFIX = String.raw`node_modules[\\/](?:\.pnpm[\\/][^\\/]+[\\/]node_modules[\\/])?`;
const vendorPattern = (pattern: string) => new RegExp(`${NODE_MODULES_PREFIX}${pattern}`);

// C++ imports a second complete grammar for preprocessor expressions.
export const CPP_MACRO_GROUP = {
  name: "shiki-cpp-macro",
  priority: 98,
  entriesAware: true,
  test: vendorPattern(String.raw`@shikijs[\\/]langs[\\/]dist[\\/]cpp-macro\.mjs$`),
};

// Match shared dependencies first. Preserve distinct entry groups for lazy features.
export const WEB_CODE_SPLITTING_GROUPS: WebChunkSplitGroup[] = [
  CPP_MACRO_GROUP,
  {
    name: "three-core",
    priority: 98,
    test: vendorPattern(String.raw`three[\\/]build[\\/]three\.core\.js$`),
  },
  {
    name: "vendor-react",
    priority: 100,
    test: vendorPattern(String.raw`(?:react|react-dom|scheduler|use-sync-external-store)[\\/]`),
  },
  {
    name: "vendor-effect-core",
    priority: 96,
    test: vendorPattern(
      String.raw`effect[\\/]dist[\\/](?!(?:Schema|ChannelSchema|internal[\\/]schema|http|http-api|rpc|socket|reactivity|encoding|workers))`,
    ),
  },
  {
    name: "vendor-effect-schema",
    priority: 94,
    test: vendorPattern(
      String.raw`effect[\\/]dist[\\/](?:Schema|ChannelSchema|internal[\\/]schema)`,
    ),
  },
  {
    name: "vendor-effect-rpc",
    priority: 92,
    test: vendorPattern(
      String.raw`(?:effect[\\/]dist[\\/](?:http|http-api|rpc|socket|reactivity|encoding|workers)|@effect[\\/])`,
    ),
  },
  {
    name: "vendor-prosemirror",
    priority: 90,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:prosemirror-[^\\/]+|orderedmap|rope-sequence|w3c-keyname|crelt)[\\/]`,
    ),
  },
  {
    name: "vendor-tiptap",
    priority: 88,
    entriesAware: true,
    test: vendorPattern(String.raw`(?:@tiptap[\\/]|(?:linkifyjs|fast-equals)[\\/])`),
  },
  {
    name: "vendor-pdfjs",
    priority: 86,
    test: vendorPattern(String.raw`pdfjs-dist[\\/]build[\\/]`),
  },
  {
    name: "vendor-office",
    priority: 82,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:@betteroffice[\\/]|(?:jszip|saxes|xmlchars|fast-xml-parser)[\\/]|@nodable[\\/]entities[\\/])`,
    ),
  },
  {
    name: "vendor-date",
    priority: 80,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:react-day-picker|date-fns)[\\/]|@(?:daypicker|date-fns)[\\/]`,
    ),
  },
  {
    name: "vendor-base-ui",
    priority: 78,
    entriesAware: true,
    test: vendorPattern(String.raw`@(?:base-ui|floating-ui)[\\/]|(?:reselect|tabbable)[\\/]`),
  },
  {
    name: "vendor-router",
    priority: 76,
    entriesAware: true,
    test: vendorPattern(String.raw`@tanstack[\\/]|isbot[\\/]`),
  },
  {
    name: "vendor-i18n",
    priority: 74,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:gt-react[\\/]dist[\\/](?!LocalStorageTranslationCache)|(?:gt-i18n|generaltranslation)[\\/]|@generaltranslation[\\/])`,
    ),
  },
  {
    name: "vendor-markdown",
    priority: 72,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:react-markdown|unified|remark-[^\\/]+|rehype-[^\\/]+|micromark[^\\/]*|mdast-[^\\/]+|hast-[^\\/]+|unist-[^\\/]+|vfile[^\\/]*|parse5|entities|hastscript|parse-entities|stringify-entities|character-entities[^\\/]*|decode-named-character-reference|property-information|html-url-attributes|bail|trough|zwitch|ccount|devlop|is-plain-obj|comma-separated-tokens|space-separated-tokens|longest-streak|markdown-table|trim-lines|dompurify)[\\/]`,
    ),
  },
  {
    name: "vendor-pierre-trees",
    priority: 70,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:@pierre[\\/]trees[\\/]|(?:preact|preact-render-to-string)[\\/])`,
    ),
  },
  {
    name: "vendor-pierre-diffs-core",
    priority: 69,
    entriesAware: true,
    test: vendorPattern(
      String.raw`(?:@pierre[\\/]diffs[\\/]dist[\\/](?:utils|renderers|managers|constants|worker)[\\/]|@pierre[\\/]patches[\\/]|(?:diff|lru_map)[\\/])`,
    ),
  },
  {
    name: "vendor-pierre-diffs",
    priority: 67,
    entriesAware: true,
    test: vendorPattern(
      String.raw`@pierre[\\/]diffs[\\/]dist[\\/](?!highlighter[\\/]backends[\\/])`,
    ),
  },
  {
    name: "vendor-lucide-core",
    priority: 66,
    entriesAware: true,
    test: vendorPattern(
      String.raw`lucide-react[\\/]dist[\\/]esm[\\/](?:createLucideIcon|shared[\\/])`,
    ),
  },
  {
    name: "vendor-lucide-a",
    priority: 64,
    entriesAware: true,
    test: vendorPattern(String.raw`lucide-react[\\/]dist[\\/]esm[\\/]icons[\\/][a-l]`),
  },
  {
    name: "vendor-lucide-b",
    priority: 62,
    entriesAware: true,
    test: vendorPattern(String.raw`lucide-react[\\/]dist[\\/]esm[\\/]icons[\\/][m-z0-9]`),
  },
  { name: "coop-contracts", priority: 56, test: /[\\/]packages[\\/]contracts[\\/]src[\\/]/ },
  {
    name: "coop-shared",
    priority: 54,
    entriesAware: true,
    test: /[\\/]packages[\\/](?:shared|provider-[^\\/]+|source-control-[^\\/]+|secret-provider-[^\\/]+|issue-tracker-[^\\/]+)[\\/]src[\\/]/,
  },
  {
    name: "coop-client-worklog",
    priority: 53,
    entriesAware: true,
    test: /[\\/]packages[\\/]client-runtime[\\/]src[\\/](?:work-log|mcpApps|errors)[\\/]/,
  },
  {
    name: "coop-client-runtime",
    priority: 52,
    entriesAware: true,
    test: /[\\/]packages[\\/]client-runtime[\\/]src[\\/](?!device[\\/])/,
  },
  {
    name: "app-state",
    priority: 46,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/](?:hooks[\\/]useSettings\.ts|state[\\/]|environments[\\/]|observability[\\/]|i18n[\\/][^\\/]+\.ts|(?:branding|env|localEnvironment|hostedPairing|guestPage|theme[^\\/]*|uiStateStore|closedViewStore|rightPanelStore|diffPanelStore|browserHistoryStore|threadPopoutStore|worktreeCleanup)\.tsx?$)/,
  },
  {
    name: "app-ui",
    priority: 44,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/](?:components[\\/]ui[\\/]|lib[\\/]|hooks[\\/]|(?:composerDraftStore|modelSelection)\.tsx?$)/,
  },
  {
    name: "app-sidebar",
    priority: 38,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/](?:Sidebar\.tsx|sidebar[\\/])/,
  },
  {
    name: "app-command-palette",
    priority: 36,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]CommandPalette/,
  },
  {
    name: "chat-telemetry",
    priority: 32,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/](?:telemetry[\\/]|ComposerTelemetryBar|composerTelemetry)/,
  },
  {
    name: "chat-timeline-plan",
    priority: 31,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/](?:TaskProgress|taskProgress|ProposedPlan|Subagent|Delegation|ChildWork|nativeChildWork)/,
  },
  {
    name: "chat-timeline-work",
    priority: 30,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/](?:WorkLog|TurnDiff|ToolCall|TimelineUserMessage|AssistantTool)/,
  },
  {
    name: "chat-timeline-work-rows",
    priority: 29,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/]Timeline(?:Work|Claude|Tool)/,
  },
  {
    name: "chat-timeline",
    priority: 28,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/](?:ThreadTimeline|MessagesTimeline|Timeline|Message)/,
  },
  {
    name: "chat-composer-editor",
    priority: 26,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/](?:components[\\/]ComposerPromptEditorTiptap|composer-rich-text-doc|composer-markdown-source|components[\\/]composerContext|components[\\/]chat[\\/](?:QueuedRuns|SlashCommand|Mention|composerCommandKey|ComposerAttachments|ComposerContext))/,
  },
  {
    name: "chat-composer",
    priority: 24,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]chat[\\/](?:ChatComposer|Composer|useComposer)/,
  },
  {
    name: "chat-git-panels",
    priority: 22,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/](?:GitActionsControl|BranchToolbar|RightPanelTabs|issue[\\/])/,
  },
  {
    name: "chat-details-preview",
    priority: 20,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/](?:components[\\/]chat[\\/]ThreadDetails|components[\\/](?:device[\\/](?!DevicePanel\.tsx)|preview[\\/](?!PreviewPanel\.tsx)))/,
  },
  {
    name: "chat-pull-requests",
    priority: 18,
    entriesAware: true,
    test: /[\\/]apps[\\/]web[\\/]src[\\/]components[\\/]pullRequest[\\/](?!PullRequestCodeTab\.tsx)/,
  },
];
