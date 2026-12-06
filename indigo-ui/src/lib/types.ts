export interface NodeInfo {
  id: string;
  address: string;
  port: number;
  model_name: string;
  is_local: boolean;
  status: string;
  managed?: boolean;
  error?: string | null;
  last_seen?: number | null;
  http_port?: number | null;
}

export interface ModelInfo {
  name: string;
  file: string;
  size_bytes?: number;
  is_projector?: boolean;
  source?: "local" | "node";
  node_id?: string;
}

export interface OpenAIModel {
  id: string;
  object: string;
  owned_by: string;
}
