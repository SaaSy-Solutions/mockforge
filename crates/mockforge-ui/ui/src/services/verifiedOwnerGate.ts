/**
 * The registry's verified-owner gate, said one way everywhere (#1900).
 *
 * The rule is the registry's: `require_verified_free_owner` in
 * crates/mockforge-registry-server/src/handlers/entitlements.rs. It refuses a
 * request when both of these hold:
 *
 *   - the organization's effective plan is Free, and
 *   - the organization owner's email address is not verified.
 *
 * It guards only what the platform pays for on a Free organization: deploying
 * a hosted mock and platform AI. AI on the member's own provider keys (BYOK)
 * is not affected, and a mock that is already running keeps serving.
 *
 * It lifts when the owner verifies their email, or when the organization
 * upgrades off the Free plan.
 *
 * Every surface that explains the gate takes its words from here: the Account
 * Settings banner, the Free plan copy on the Billing and Pricing pages, the
 * notice before a deploy, and a refusal at the Deploy control. A surface that
 * needs other words adds them here. No screen writes its own account of the
 * rule, because the two facts a screen gets wrong on its own are whose email
 * it is (the owner's, which is not the reader's unless the reader owns the
 * organization) and that upgrading lifts it as well as verifying.
 */

/** What a Free organization cannot do while its owner's email is unverified. */
const BLOCKED_ACTIONS = ['deploy a hosted mock', 'use platform AI'] as const;

/** What the gate does not touch. */
const EXEMPTION = 'AI with your own provider keys is not affected.';

/** The rule itself, true for every reader. */
const RULE = `On the Free plan, an organization cannot ${BLOCKED_ACTIONS.join(' or ')} until its owner's email is verified. ${EXEMPTION}`;

/** How it lifts, without assuming the reader is the owner. */
const FIX = 'The owner can lift it by verifying their email, or the organization can upgrade to a paid plan.';

export const verifiedOwnerGateCopy = {
  /** The Free plan card on the Billing and Pricing pages. */
  planNote: `${RULE} If you own the organization, verify your email. Otherwise its owner has to, or the organization can upgrade to a paid plan.`,
  /**
   * Account Settings, shown to a reader whose own email is not verified. It
   * cannot know whether the reader owns an organization, so it says both.
   */
  accountNotice: `${RULE} That includes every organization you own. For one that someone else owns, it is the owner's email that matters, not yours. Verifying this email lifts it for the organizations you own, and upgrading an organization lifts it for that one.`,
  /** Before a deploy, for the owner of an organization the gate is blocking. */
  ownerNotice: `This organization is on the Free plan and you are its owner, so it cannot ${BLOCKED_ACTIONS.join(' or ')} until your email is verified. ${EXEMPTION} Verifying your email lifts this, and so does upgrading the organization.`,
  /** The owner's call to action, for the same reader as `ownerNotice`. */
  ownerTitle: 'Verify your email before deploying',
  /** A deploy the registry refused, for any reader. */
  refusal: `The registry refused this deploy. ${RULE} ${FIX}`,
} as const;

/** How the registry names this gate when it refuses a request. */
const REFUSAL = /organization owner('|\u2019)s email/i;

/**
 * Whether an error from the registry is this gate's refusal, so the caller can
 * say in full what the registry says in one line.
 */
export function isVerifiedOwnerRefusal(message: string): boolean {
  return REFUSAL.test(message);
}
