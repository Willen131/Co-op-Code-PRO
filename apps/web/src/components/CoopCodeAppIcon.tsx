import appIconUrl from "../../../../assets/prod/coop-code-19pct.svg";

export function CoopCodeAppIcon(props: { readonly className?: string }) {
  return <img src={appIconUrl} alt="" className={props.className} />;
}
