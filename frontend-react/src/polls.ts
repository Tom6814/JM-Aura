import { api } from './api'

export interface PollOption {
  id: string
  text: string
  votes?: number
}

export interface Poll {
  id: string
  title: string
  description?: string
  options: PollOption[]
  multiple?: boolean
  max_choices?: number
  experimental?: boolean
  enabled?: boolean
  open?: boolean
  created_at?: number
  updated_at?: number
  ends_at?: number
  total_voters?: number
}

export interface MyVote {
  options?: string[]
  voted_at?: number
}

export function fetchPolls() {
  return api.get<{ polls: Poll[] }>('/api/polls')
}

export function fetchPoll(id: string) {
  return api.get<{ poll: Poll }>(`/api/polls/${encodeURIComponent(id)}`)
}

export function fetchMyVote(id: string) {
  return api.get<{ vote: MyVote }>(`/api/polls/${encodeURIComponent(id)}/mine`)
}

export function votePoll(id: string, options: string[]) {
  return api.post<{ poll: Poll; vote: MyVote }>(`/api/polls/${encodeURIComponent(id)}/vote`, {
    option_ids: options,
  })
}

export function unvotePoll(id: string) {
  return api.del<{ deleted?: boolean; poll?: Poll }>(`/api/polls/${encodeURIComponent(id)}/vote`)
}

export function fmtPollTime(ms?: number): string {
  if (!ms) return ''
  return new Date(ms).toLocaleString()
}
