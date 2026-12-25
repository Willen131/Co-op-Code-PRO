// The production icon, as GitHub shows the Co-op Code app, whatever this build's channel.
import appIconUrl from "../../../../assets/prod/coop-code-web-apple-touch-180.png";

export function CoopCodeAppIcon(props: { readonly className?: string }) {
  return <img src={appIconUrl} alt="" className={props.className} />;
}
