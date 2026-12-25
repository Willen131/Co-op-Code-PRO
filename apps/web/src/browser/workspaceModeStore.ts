import { create } from "zustand";

const useWorkspaceMode = create<{ readonly chat: boolean; readonly visited: boolean }>(() => ({
  chat: false,
  visited: false,
}));

export function isChatWorkspaceActive(): boolean {
  return useWorkspaceMode.getState().chat;
}

export function setChatWorkspaceActive(chat: boolean): void {
  if (isChatWorkspaceActive() === chat) return;
  useWorkspaceMode.setState((state) => ({ chat, visited: state.visited || chat }));
}

export function useChatWorkspaceMode(): boolean {
  return useWorkspaceMode((state) => state.chat);
}

export function useChatWorkspaceVisited(): boolean {
  return useWorkspaceMode((state) => state.visited);
}

export function resetWorkspaceMode(): void {
  useWorkspaceMode.setState(useWorkspaceMode.getInitialState());
}
