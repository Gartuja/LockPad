import React from "react";

interface IconProps {
  size?: number;
  className?: string;
}

/** Notepad with a padlock in front — LockPad brand emblem */
export const LockPadIcon: React.FC<IconProps> = ({ size = 16, className }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    className={className}
    aria-hidden="true"
  >
    {/* Notepad body */}
    <path
      d="M5 3.5A1.5 1.5 0 0 1 6.5 2h7.3a1.5 1.5 0 0 1 1.06.44l2.7 2.7A1.5 1.5 0 0 1 18 6.2V11"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <path
      d="M11 20H6.5A1.5 1.5 0 0 1 5 18.5v-15"
      stroke="currentColor"
      strokeWidth="1.8"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <path
      d="M14 2.3V5a1 1 0 0 0 1 1h2.7"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
      strokeLinejoin="round"
    />
    <path
      d="M8 9h4.5M8 12.5h2.5"
      stroke="currentColor"
      strokeWidth="1.6"
      strokeLinecap="round"
    />
    {/* Padlock in front */}
    <path
      d="M14.2 14v-1.6a2.3 2.3 0 0 1 4.6 0V14"
      stroke="currentColor"
      strokeWidth="1.75"
      strokeLinecap="round"
    />
    <rect
      x="12.5"
      y="14"
      width="8"
      height="7"
      rx="1.6"
      fill="currentColor"
    />
    <circle cx="16.5" cy="17.5" r="0.9" fill="#0b1536" />
  </svg>
);

/** Broadcast waves + dot icon (3 arcs + dot at bottom) for file/note sharing */
export const ShareSignalIcon: React.FC<IconProps> = ({ size = 18, className }) => (
  <svg
    width={size}
    height={size}
    viewBox="0 0 24 24"
    fill="none"
    className={className}
    aria-hidden="true"
  >
    <path
      d="M3.2 8.8a12.5 12.5 0 0 1 17.6 0"
      stroke="currentColor"
      strokeWidth="2.3"
      strokeLinecap="round"
    />
    <path
      d="M6.4 12.2a8 8 0 0 1 11.2 0"
      stroke="currentColor"
      strokeWidth="2.3"
      strokeLinecap="round"
    />
    <path
      d="M9.6 15.6a3.5 3.5 0 0 1 4.8 0"
      stroke="currentColor"
      strokeWidth="2.3"
      strokeLinecap="round"
    />
    <circle cx="12" cy="19.5" r="2.1" fill="currentColor" />
  </svg>
);
