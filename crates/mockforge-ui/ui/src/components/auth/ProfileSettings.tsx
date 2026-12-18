import React, { useState } from 'react';
import { Button } from '../ui/button';
import { Input } from '../ui/input';
import {
  Dialog,
  DialogContent,
  DialogHeader,
  DialogTitle,
  DialogDescription,
  DialogFooter,
  DialogClose,
} from '../ui/Dialog';
import { useAuthStore } from '../../stores/useAuthStore';
import { authApi } from '../../services/authApi';

interface ProfileSettingsProps {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  /** Opens Account Settings, where the account's email address is changed. */
  onChangeEmail?: () => void;
}

/**
 * The username, and in local mode a display address kept in this browser.
 *
 * The account's email address is not edited here. It is where password-reset
 * links and security notices go, so changing it on the strength of a session
 * alone would let a stolen session take the account over. In cloud mode it
 * changes only in Account Settings, which asks for the current password and
 * for a link to be opened from the new inbox.
 */
export function ProfileSettings({ open, onOpenChange, onChangeEmail }: ProfileSettingsProps) {
  const { user, updateProfile } = useAuthStore();
  // Local mode has no account behind the profile: its address is a display
  // name for collaborators, kept in this browser.
  const isCloud = authApi.isCloud();
  const [formData, setFormData] = useState({
    username: user?.username || '',
    email: user?.email || '',
  });
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [errors, setErrors] = useState<Record<string, string>>({});

  // Reset form when user changes or modal opens
  React.useEffect(() => {
    if (user && open) {
      setFormData({
        username: user.username,
        email: user.email || '',
      });
      setErrors({});
    }
  }, [user, open]);

  const validateForm = () => {
    const newErrors: Record<string, string> = {};

    if (!formData.username.trim()) {
      newErrors.username = 'Username is required';
    } else if (formData.username.length < 3) {
      newErrors.username = 'Username must be at least 3 characters';
    }

    if (!isCloud && formData.email && !/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(formData.email)) {
      newErrors.email = 'Please enter a valid email address';
    }

    setErrors(newErrors);
    return Object.keys(newErrors).length === 0;
  };

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();

    if (!validateForm() || !user) return;

    setIsSubmitting(true);

    try {
      await updateProfile({
        ...user,
        username: formData.username.trim(),
        // In cloud mode the registry owns the address and reports it back;
        // this form never sends one.
        email: isCloud ? user.email : formData.email.trim() || user.email,
      });

      onOpenChange(false);
    } catch (err) {
      const message = err instanceof Error ? err.message : 'Failed to update profile. Please try again.';
      setErrors({ general: message });
    } finally {
      setIsSubmitting(false);
    }
  };

  const handleInputChange = (field: string, value: string) => {
    setFormData(prev => ({ ...prev, [field]: value }));
    // Clear error when user starts typing
    if (errors[field]) {
      setErrors(prev => ({ ...prev, [field]: '' }));
    }
  };

  if (!user) return null;

  return (
    <Dialog open={open} onOpenChange={onOpenChange}>
      <DialogContent className="sm:max-w-md bg-card">
        <DialogHeader className="space-y-2">
          <DialogTitle className="text-xl font-semibold text-foreground">Profile Settings</DialogTitle>
          <DialogDescription className="text-sm text-muted-foreground leading-relaxed">
            Update your username. Your email address is managed in Account Settings.
          </DialogDescription>
          <DialogClose onClick={() => onOpenChange(false)} />
        </DialogHeader>

        <form onSubmit={handleSubmit} className="space-y-4">
          {errors.general && (
            <div className="text-sm text-destructive bg-destructive/10 p-3 rounded-md">
              {errors.general}
            </div>
          )}

          <div className="space-y-2">
            <label htmlFor="username" className="text-sm font-medium text-foreground">
              Username
            </label>
            <Input
              id="username"
              type="text"
              value={formData.username}
              onChange={(e) => handleInputChange('username', e.target.value)}
              placeholder="Enter your username"
              className={`bg-card text-foreground placeholder:text-gray-500 dark:placeholder:text-gray-400 ${errors.username ? 'border-destructive' : ''}`}
            />
            {errors.username && (
              <p className="text-sm text-destructive">{errors.username}</p>
            )}
          </div>

          {isCloud ? (
            <div className="space-y-2">
              <label className="text-sm font-medium text-foreground">Email</label>
              <p className="text-sm text-foreground break-all" data-testid="profile-email">
                {user.email || 'Not set'}
              </p>
              <p className="text-xs text-muted-foreground">
                Changing your sign-in email asks for your password and a confirmation link
                sent to the new address.
              </p>
              {onChangeEmail && (
                <Button type="button" variant="outline" size="sm" onClick={onChangeEmail}>
                  Change email
                </Button>
              )}
            </div>
          ) : (
            <div className="space-y-2">
              <label htmlFor="email" className="text-sm font-medium text-foreground">
                Email
              </label>
              <Input
                id="email"
                type="email"
                value={formData.email}
                onChange={(e) => handleInputChange('email', e.target.value)}
                placeholder="you@company.com"
                aria-describedby="profile-email-help"
                className={`bg-card text-foreground placeholder:text-gray-500 dark:placeholder:text-gray-400 ${errors.email ? 'border-destructive' : ''}`}
              />
              <p id="profile-email-help" className="text-xs text-muted-foreground">
                Shown to collaborators. This admin UI keeps it in this browser only.
              </p>
              {errors.email && (
                <p className="text-sm text-destructive">{errors.email}</p>
              )}
            </div>
          )}

          <div className="space-y-2">
            <label className="text-sm font-medium text-foreground">
              Role
            </label>
            <div className="flex items-center gap-2">
              <span className={`text-xs px-2 py-1 rounded-full ${
                user.role === 'admin'
                  ? 'bg-danger-100 text-danger-700 dark:bg-danger-900/30 dark:text-danger-300'
                  : 'bg-info-100 text-info-700 dark:bg-info-900/30 dark:text-info-300'
              }`}>
                {user.role === 'admin' ? '🔑' : '👁️'} {user.role}
              </span>
              <span className="text-sm text-muted-foreground">
                (Contact administrator to change role)
              </span>
            </div>
          </div>

          {user.created_at && (
            <div className="space-y-2">
              <label className="text-sm font-medium text-gray-900 dark:text-gray-100">
                Member since
              </label>
              <div className="text-sm text-gray-600 dark:text-gray-400">
                {new Date(user.created_at).toLocaleDateString(undefined, {
                  year: 'numeric',
                  month: 'long',
                  day: 'numeric',
                })}
              </div>
            </div>
          )}
        </form>

        <DialogFooter>
          <Button
            type="button"
            variant="outline"
            onClick={() => onOpenChange(false)}
            disabled={isSubmitting}
          >
            Cancel
          </Button>
          <Button
            type="submit"
            onClick={handleSubmit}
            disabled={isSubmitting}
          >
            {isSubmitting ? 'Saving...' : 'Save Changes'}
          </Button>
        </DialogFooter>
      </DialogContent>
    </Dialog>
  );
}
