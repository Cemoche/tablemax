import { LockOpen, ShieldAlert } from "lucide-react";
import { sessionTlsRisk, type TlsRisk } from "../../lib/ssl";
import { strings } from "../../lib/strings";
import { tip } from "../../lib/tooltip";
import type { ConnectionConfig, SessionSecurity, SslMode } from "../../lib/types";
import type { Workspace } from "../../stores/workspaces";

const t = strings.tlsIndicator;

const LABEL: Record<TlsRisk, string> = {
  cleartext: t.cleartext,
  cleartextPastSsh: t.session.offPastSsh,
  maybeCleartext: t.maybeCleartext,
  unverified: t.unverified,
};

/** "Not encrypted" (past the SSH server) / "Encryption not guaranteed" / "Certificate not verified". */
export const tlsRiskLabel = (risk: TlsRisk): string => LABEL[risk];

/** The state, then what it gives up (PR #596's consequence sentences). */
export const tlsRiskTip = (risk: TlsRisk): string =>
  t.tip(
    tlsRiskLabel(risk),
    risk === "unverified" ? strings.tls.unverifiedConsequence : strings.tls.cleartextConsequence,
  );

/**
 * The risk of a connection, or null (none, or the connection is gone): what its open
 * session negotiated when `security` is given (#612), else what its saved mode implies.
 */
export const riskOf = (
  cfg: ConnectionConfig | undefined,
  security?: SessionSecurity | null,
): TlsRisk | null => (cfg ? sessionTlsRisk(cfg, security) : null);

/**
 * The session state that applies to a workspace: only while it is connected (a
 * disconnected or reconnecting workspace may negotiate differently next time).
 */
export const liveSecurity = (
  w: Pick<Workspace, "status" | "security"> | undefined,
): SessionSecurity | null => (w?.status === "connected" ? (w.security ?? null) : null);

/**
 * The open session's state in words, or null when the driver did not report it. Under
 * prefer, TLS is only said of this connection, now (#612): never a plain "Encrypted".
 */
export const sessionStateLabel = (security: SessionSecurity | null, mode: SslMode | undefined): string | null => {
  switch (security?.tls) {
    case "verified":
      return t.session.verified;
    case "verifiedCa":
      return t.session.verifiedCa;
    case "unverified":
      return mode === "prefer" ? t.session.encryptedNowOnly : t.session.unverified;
    case "off":
      return security.sshTunnel ? t.session.offPastSsh : t.session.off;
    default:
      return null;
  }
};

interface Props {
  risk: TlsRisk;
  /** Lets a row or a button point its description at the indicator. */
  id?: string;
  /** Show the label next to the icon (the list row, the popover); icon only otherwise. */
  withText?: boolean;
  /**
   * Colour the icon with the state's mark token (danger for clear text, warning for an
   * unverified certificate). Off on a coloured background (the status pill), where the icon
   * takes the surrounding text colour: the state reads from its shape and name, never colour alone.
   */
  tinted?: boolean;
}

/**
 * A discreet, permanent mark that a connection is not encrypted or that its server's
 * certificate is not verified (#602). Informative, not an alarm: a small icon (open lock /
 * shield), its name as accessible name, the consequence as tooltip. It does nothing when
 * clicked and never changes a mode.
 */
export function TlsIndicator({ risk, id, withText = false, tinted = true }: Props) {
  const label = tlsRiskLabel(risk);
  const clear = risk === "cleartext" || risk === "cleartextPastSsh";
  const Icon = clear ? LockOpen : ShieldAlert;
  const iconColor = !tinted ? "" : clear ? "text-danger-text" : "text-warning";
  return (
    <span
      id={id}
      role="img"
      aria-label={label}
      data-tls-risk={risk}
      {...tip(tlsRiskTip(risk))}
      className="inline-flex shrink-0 items-center gap-1"
    >
      <Icon aria-hidden className={`size-3.5 shrink-0 ${iconColor}`} strokeWidth={2} />
      {withText && <span className="text-xs whitespace-nowrap">{label}</span>}
    </span>
  );
}
