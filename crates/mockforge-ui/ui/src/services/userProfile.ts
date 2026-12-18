import type { User } from '../types';
import { authApi } from './authApi';

/**
 * Save editable profile fields; cloud authorization remains enforced by the registry.
 *
 * The email address is never sent. In cloud mode the registry refuses to
 * change it through the profile (it is where password resets go, so it has a
 * confirmed two-step flow of its own in Account Settings), and the saved
 * profile keeps the address the registry reports. In local mode there is no
 * account to change, so the address stays what was typed, in this browser.
 */
export async function saveUserProfile(current: User | null, userData: User): Promise<User> {
  const patch: { username?: string } = {};
  if (current?.username !== userData.username) patch.username = userData.username;

  let updatedUser = userData;

  // Cloud mode persists to the registry; local mode keeps client-side state
  // since the OSS admin doesn't back users with a mutable profile store.
  if (authApi.isCloud() && Object.keys(patch).length > 0) {
    const profile = await authApi.updateProfile(patch);
    updatedUser = {
      ...userData,
      id: profile.user_id,
      username: profile.username,
      email: profile.email,
    };
  }
  return updatedUser;
}
