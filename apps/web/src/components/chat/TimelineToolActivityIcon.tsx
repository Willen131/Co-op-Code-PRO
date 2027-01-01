import { PullRequestGlyph } from "../pullRequest/pullRequestIcons";
import { type ToolActivityIcon } from "@coop-code/contracts";
import { toolActivityFaviconUrl } from "@coop-code/shared/favicon";
import { getProjectFaviconCacheKey } from "@coop-code/shared/projectFavicon";
import { use, useState } from "react";
import { CoopWordmark } from "../CoopWordmark";
import {
  BotIcon,
  BrainIcon,
  CheckIcon,
  CircleAlertIcon,
  EyeIcon,
  GlobeIcon,
  Layers2Icon,
  ListTodoIcon,
  MessageCircleIcon,
  SearchIcon,
  SmartphoneIcon,
  SquarePenIcon,
  TerminalIcon,
  WrenchIcon,
  Code2Icon,
  XIcon,
  ZapIcon,
} from "lucide-react";
import { useAssetUrlState } from "../../assets/assetUrls";
import { LRUCache } from "../../lib/lruCache";
import { cn } from "~/lib/utils";
import { TimelineRowCtx } from "./timelineRowContext";

export type WorkEntryIconName =
  | "bot"
  | "brain"
  | "browser"
  | "check"
  | "list-todo"
  | "circle-alert"
  | "computer"
  | "code"
  | "device"
  | "eye"
  | "globe"
  | "hammer"
  | "message-circle"
  | "search"
  | "square-pen"
  | "terminal"
  | "pull-request"
  | "coop-code"
  | "wrench"
  | "x"
  | "zap";

function BrowserAppIcon({
  className,
  strokeWidth = 1.9,
}: {
  className: string;
  strokeWidth?: number | undefined;
}) {
  return (
    <svg
      viewBox="0 0 24 24"
      fill="none"
      stroke="currentColor"
      strokeWidth={strokeWidth}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={className}
      aria-hidden
    >
      <path d="M8.5 19H7.2C4.4 19 3 17.5 3 14.6V7.4C3 4.5 4.5 3 7.4 3h8.2C18.5 3 20 4.5 20 7.4v2.4" />
      <circle cx="7.4" cy="7.2" r="0.75" fill="currentColor" stroke="none" />
      <path d="M11.2 7.2h4.3" />
      <path d="m12.4 11.4 7.5 2.6-3.4 1.6-1.5 3.6z" fill="currentColor" stroke="none" />
    </svg>
  );
}

export function ToolActivityIconView(props: {
  icon: ToolActivityIcon | undefined;
  fallbackName: WorkEntryIconName;
  className: string;
  muted: boolean;
  strokeWidth?: number | undefined;
}) {
  const { resolvedTheme } = use(TimelineRowCtx);
  const fallbackClassName = cn(props.className, props.muted && "opacity-70 light:brightness-60");
  if (!props.icon) {
    return (
      <WorkEntryIcon
        name={props.fallbackName}
        className={fallbackClassName}
        strokeWidth={props.strokeWidth}
      />
    );
  }
  if (props.icon._tag === "website") {
    const src = toolActivityFaviconUrl(props.icon, resolvedTheme, 32);
    return src ? (
      <ToolActivityImageIcon
        key={src}
        cacheKey={src}
        src={src}
        fallbackName={props.fallbackName}
        className={props.className}
        muted={props.muted}
        strokeWidth={props.strokeWidth}
      />
    ) : (
      <WorkEntryIcon
        name={props.fallbackName}
        className={fallbackClassName}
        strokeWidth={props.strokeWidth}
      />
    );
  }
  if (props.icon._tag === "themed-logo") {
    const src =
      resolvedTheme === "dark"
        ? (props.icon.logoUrlDark ?? props.icon.logoUrl)
        : props.icon.logoUrl;
    if (!src.startsWith("data:image/"))
      return (
        <WorkEntryIcon
          name={props.fallbackName}
          className={fallbackClassName}
          strokeWidth={props.strokeWidth}
        />
      );
    return (
      <ToolActivityImageIcon
        key={src}
        cacheKey={src}
        src={src}
        fallbackName={props.fallbackName}
        className={props.className}
        muted={props.muted}
        strokeWidth={props.strokeWidth}
      />
    );
  }
  return (
    <NativeAppToolActivityIcon
      app={props.icon.app}
      fallbackName={props.fallbackName}
      className={cn(props.className, "size-5")}
      muted={props.muted}
      strokeWidth={props.strokeWidth}
    />
  );
}

function NativeAppToolActivityIcon(props: {
  app: Extract<ToolActivityIcon, { readonly _tag: "native-app" }>["app"];
  fallbackName: WorkEntryIconName;
  className: string;
  muted: boolean;
  strokeWidth?: number | undefined;
}) {
  const { activeThreadEnvironmentId } = use(TimelineRowCtx);
  const asset = useAssetUrlState(activeThreadEnvironmentId, {
    _tag: "native-app-icon",
    app: props.app,
  });
  if (asset._tag !== "Success") {
    return (
      <WorkEntryIcon
        name={props.fallbackName}
        className={cn(props.className, props.muted && "opacity-70 light:brightness-60")}
        strokeWidth={props.strokeWidth}
      />
    );
  }
  const cacheKey = getProjectFaviconCacheKey(
    activeThreadEnvironmentId,
    JSON.stringify(props.app),
    asset.url,
  );
  return (
    <ToolActivityImageIcon
      key={cacheKey}
      cacheKey={cacheKey}
      src={asset.url}
      fallbackName={props.fallbackName}
      className={props.className}
      muted={props.muted}
      strokeWidth={props.strokeWidth}
    />
  );
}

const loadedToolActivityIconSrcs = new LRUCache<string>(128, 512 * 1024);

function ToolActivityImageIcon(props: {
  cacheKey: string;
  src: string;
  fallbackName: WorkEntryIconName;
  className: string;
  muted: boolean;
  strokeWidth?: number | undefined;
}) {
  const [displayedSrc, setDisplayedSrc] = useState<string | null>(() =>
    loadedToolActivityIconSrcs.get(props.cacheKey),
  );
  const isLoading = displayedSrc !== props.src;
  const handleLoadError = (failedSrc: string) => {
    if (loadedToolActivityIconSrcs.get(props.cacheKey) === failedSrc) {
      loadedToolActivityIconSrcs.delete(props.cacheKey);
    }
    setDisplayedSrc((currentSrc) => (currentSrc === failedSrc ? null : currentSrc));
  };
  return (
    <>
      {displayedSrc === null ? (
        <WorkEntryIcon
          name={props.fallbackName}
          className={cn(props.className, props.muted && "opacity-70 light:brightness-60")}
          strokeWidth={props.strokeWidth}
        />
      ) : null}
      {displayedSrc ? (
        <span
          className={cn(
            props.className,
            "inline-block overflow-hidden rounded-xs bg-background",
            props.muted && "dark:opacity-70",
          )}
        >
          <img
            src={displayedSrc}
            alt=""
            aria-hidden
            decoding="async"
            referrerPolicy="no-referrer"
            className={cn("block size-full object-contain", props.muted && "light:brightness-70")}
            onError={() => handleLoadError(displayedSrc)}
          />
        </span>
      ) : null}
      {isLoading ? (
        <img
          src={props.src}
          alt=""
          aria-hidden
          decoding="async"
          referrerPolicy="no-referrer"
          className="hidden"
          onLoad={() => {
            const approximateBytes = (props.cacheKey.length + props.src.length) * 2;
            loadedToolActivityIconSrcs.set(props.cacheKey, props.src, approximateBytes);
            setDisplayedSrc(props.src);
          }}
          onError={() => handleLoadError(props.src)}
        />
      ) : null}
    </>
  );
}

function WorkEntryIcon({
  name,
  className,
  strokeWidth,
}: {
  name: WorkEntryIconName;
  className: string;
  strokeWidth?: number | undefined;
}) {
  const iconProps =
    strokeWidth !== undefined
      ? { className, strokeWidth, "aria-hidden": true as const }
      : { className, "aria-hidden": true as const };
  switch (name) {
    case "pull-request":
      return <PullRequestGlyph.pullRequest {...iconProps} />;
    case "bot":
      return <BotIcon {...iconProps} />;
    case "brain":
      return <BrainIcon {...iconProps} />;
    case "browser":
    case "computer":
      return <BrowserAppIcon className={className} strokeWidth={strokeWidth} />;
    case "code":
      return <Code2Icon {...iconProps} />;
    case "device":
      return <SmartphoneIcon {...iconProps} />;
    case "coop-code":
      return <CoopWordmark className={className} aria-hidden />;
    case "check":
      return <CheckIcon {...iconProps} />;
    case "list-todo":
      return <ListTodoIcon {...iconProps} />;
    case "circle-alert":
      return <CircleAlertIcon {...iconProps} />;
    case "eye":
      return <EyeIcon {...iconProps} />;
    case "globe":
      return <GlobeIcon {...iconProps} />;
    case "hammer":
      return <Layers2Icon {...iconProps} />;
    case "search":
      return <SearchIcon {...iconProps} />;
    case "message-circle":
      return <MessageCircleIcon {...iconProps} />;
    case "square-pen":
      return <SquarePenIcon {...iconProps} />;
    case "terminal":
      return <TerminalIcon {...iconProps} />;
    case "wrench":
      return <WrenchIcon {...iconProps} />;
    case "x":
      return <XIcon {...iconProps} />;
    case "zap":
      return <ZapIcon {...iconProps} />;
  }
}
