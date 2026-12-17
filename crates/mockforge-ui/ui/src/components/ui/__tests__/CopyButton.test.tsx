import { render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import userEvent from '@testing-library/user-event';
import { CopyButton } from '../CopyButton';

const writeText = vi.fn();
const execCommand = vi.fn();

function clipboard({ modern = true, legacy = true } = {}) {
  Object.assign(navigator, { clipboard: { writeText } });
  writeText.mockReset();
  if (modern) writeText.mockResolvedValue(undefined);
  else writeText.mockRejectedValue(new Error('NotAllowedError: write permission denied'));
  // The fallback the copy helper uses where the Clipboard API is unavailable.
  document.execCommand = execCommand;
  execCommand.mockReset().mockReturnValue(legacy);
}

const button = () => screen.getByRole('button', { name: 'Copy mock URL' });
const status = () => screen.getByRole('status');
const alert = () => screen.queryByRole('alert');

describe('CopyButton', () => {
  beforeEach(() => {
    clipboard();
  });

  afterEach(() => {
    vi.restoreAllMocks();
  });

  it('puts its value on the clipboard and says so', async () => {
    render(<CopyButton value="https://petstore.example.test" label="Copy mock URL" />);

    await userEvent.click(button());

    expect(writeText).toHaveBeenCalledWith('https://petstore.example.test');
    expect(button()).toHaveAttribute('title', 'Copied');
    expect(status()).toHaveTextContent('Mock URL copied');
    // Nothing failed, so nothing says so.
    expect(alert()?.textContent).toBe('');
  });

  it('is named for what it copies, not only by an icon', () => {
    render(<CopyButton value="mfm_abc123" label="Copy management token" />);

    expect(screen.getByRole('button', { name: 'Copy management token' })).toHaveAttribute('title', 'Copy');
  });

  it("goes back to 'Copy' after a moment", async () => {
    render(<CopyButton value="https://petstore.example.test" label="Copy mock URL" />);
    await userEvent.click(button());
    await screen.findByText('Mock URL copied');

    await waitFor(() => expect(button()).toHaveAttribute('title', 'Copy'), { timeout: 3000 });

    expect(status().textContent).toBe('');
  });

  it('falls back to the older copy path where the Clipboard API refuses', async () => {
    clipboard({ modern: false });
    render(<CopyButton value="https://petstore.example.test" label="Copy mock URL" />);

    await userEvent.click(button());

    expect(execCommand).toHaveBeenCalledWith('copy');
    expect(button()).toHaveAttribute('title', 'Copied');
    expect(status()).toHaveTextContent('Mock URL copied');
  });

  it('never shows a failed copy as a successful one', async () => {
    clipboard({ modern: false, legacy: false });
    const onCopyFailed = vi.fn();
    render(<CopyButton value="https://petstore.example.test" label="Copy mock URL" onCopyFailed={onCopyFailed} />);

    await userEvent.click(button());

    expect(button()).toHaveAttribute('title', 'Copy failed');
    expect(alert()).toHaveTextContent('Copy failed. Select the text and copy it manually.');
    expect(screen.queryByText('Mock URL copied')).not.toBeInTheDocument();
    expect(onCopyFailed).toHaveBeenCalledTimes(1);
  });

  it('can be pressed again while it still shows the last result', async () => {
    render(<CopyButton value="https://petstore.example.test" label="Copy mock URL" />);
    await userEvent.click(button());
    await screen.findByText('Mock URL copied');

    await userEvent.click(button());

    expect(writeText).toHaveBeenCalledTimes(2);
    expect(button()).toHaveAttribute('title', 'Copied');
  });

  it('copies for a revealed management token, where the field reports a failure itself', async () => {
    clipboard({ modern: false, legacy: false });
    const onCopyFailed = vi.fn();
    render(<CopyButton value="mfm_abc123" label="Copy management token" onCopyFailed={onCopyFailed} />);

    await userEvent.click(screen.getByRole('button', { name: 'Copy management token' }));

    expect(writeText).toHaveBeenCalledWith('mfm_abc123');
    expect(onCopyFailed).toHaveBeenCalledTimes(1);
  });
});
