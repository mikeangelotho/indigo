export interface Attachment {
  id: string;
  name: string;
  type: "image" | "file";
  url: string;
}
export type MessageContent =
  | string
  | (
      | { type: "text"; text: string }
      | { type: "image_url"; image_url: { url: string } }
    )[];
export interface ToolCall {
  id: string;
  function_name: string;
  arguments: string;
  result?: string;
  status?: "pending" | "executing" | "completed" | "error";
}
export interface Message {
  id: string;
  role: "user" | "assistant" | "system";
  content: MessageContent;
  timestamp: number;
  attachments?: Attachment[];
  toolCalls?: ToolCall[];
}
